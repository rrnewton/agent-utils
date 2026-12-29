// Tests for web/src/view/channel/ on its own: the module built as the page build builds it and held
// directly, on plain stand-in nodes (`#624 voice-page-modularity`). The page's behaviour over the same
// module, on the fixture's DOM, is tested in ../page/.

import { test } from "node:test";
import assert from "node:assert/strict";

import { moduleForTests } from "../../../web/build.mjs";

/** The channel's rows as the DOM draws them (web/src/view/channel). */
const CHANNEL_VIEW = await moduleForTests("src/view/channel/index.ts");

/** A stand-in element: a tag, a class and children; a string child is a text node. */
const node = (tag, kids = [], className = "") => ({
  nodeType: 1, tagName: tag.toUpperCase(), className,
  childNodes: kids.map((kid) => (typeof kid === "string" ? { nodeType: 3, textContent: kid } : kid)),
});

test("`#624 voice-page-modularity`: a drawn body read into the fold model's runs, from the module alone", () => {
  const { foldRuns, textNodesOf, RESTATED_CLASS } = CHANNEL_VIEW;
  const body = node("div", [node("p", ["Here ", node("code", ["x"]), " is"]), node("pre", ["a\nb"]), node("table", [node("tr", [node("td", ["c"]), node("td", ["d"])])])]);
  assert.deepStrictEqual(foldRuns(body), [["t", "\nHere "], ["m", "x"], ["t", " is\n"], ["p", "a\nb"], ["w", "c d"]]);
  assert.equal(foldRuns(node("div", [node("details", ["?"])])), null, "an element with no rule was read");
  assert.deepStrictEqual(foldRuns(node("div", [node("p", [node("span", ["said"], RESTATED_CLASS), "rest"])]), RESTATED_CLASS),
    [["t", "\nrest\n"]]);
  assert.equal(textNodesOf(node("pre", ["a", node("b", ["c"])]), "|"), "a|c");
});

test("`#1585 linked-message-always-expanded`: a landing opens its folded row whole, from the module alone", () => {
  const { expandLandedRow } = CHANNEL_VIEW;
  const landedRow = (collapsed, detailsOpen = []) => {
    let clicks = 0;
    const fold = { click: () => { clicks += 1; } };
    const details = detailsOpen.map((open) => ({ open }));
    const row = {
      getAttribute: (name) => (name === "data-collapsed" ? collapsed : null),
      querySelector: (selector) => (selector === ".fold" ? fold : null),
      querySelectorAll: (selector) => (selector === "details" ? details : []),
    };
    return { row, clicks: () => clicks, details };
  };
  const folded = landedRow("true", [false, true]);
  assert.equal(expandLandedRow(folded.row), true, "a folded landing was not opened");
  assert.equal(folded.clicks(), 1, "the row's own fold control was not used, so its kept-open record would not hold");
  assert.deepStrictEqual(folded.details.map((one) => one.open), [true, true], "a fold inside the row was left shut");
  const open = landedRow("false", [true]);
  assert.equal(expandLandedRow(open.row), false, "an open landing was touched");
  assert.equal(open.clicks(), 0, "an open row's fold was clicked");
  const plain = landedRow(null, []);
  assert.equal(expandLandedRow(plain.row), false, "a row with no fold was touched");
  assert.equal(plain.clicks(), 0, "a row with no fold was clicked");
});

test("`#624 voice-page-modularity`: a time's title is worded again as the pointer reaches it, from the module alone", () => {
  const { freshenDayTitle, rowTime, EDITED_MARK } = CHANNEL_VIEW;
  const timeEl = (className, at, text) => {
    const attrs = new Map([["datetime", at.toISOString()], ["title", "stale"], ["aria-label", "stale"]]);
    return { tagName: "TIME", className, textContent: text, getAttribute: (name) => attrs.get(name) ?? null,
      setAttribute: (name, value) => attrs.set(name, String(value)), attrs };
  };
  const now = new Date();
  const time = timeEl("msg-time", now, "9:10 AM");
  freshenDayTitle({ target: time });
  assert.match(time.attrs.get("title"), /^Today, .*, 9:10 AM$/);
  assert.equal(time.attrs.get("aria-label"), time.attrs.get("title"));
  const edited = timeEl(EDITED_MARK, now, "edited");
  freshenDayTitle({ target: edited });
  assert.match(edited.attrs.get("title"), /^Edited Today, /);
  assert.equal(edited.attrs.get("aria-label"), "stale", "an edited mark's name was worded as a time's");
  const other = timeEl("other", now, "x");
  freshenDayTitle({ target: other });
  assert.equal(other.attrs.get("title"), "stale");
  assert.equal(rowTime(null), null);
});

test("`#624 voice-page-modularity`: where a search's words are in a row, from the module alone", () => {
  const { hitRanges, textHits, textRunsOf, findableParts, anchorsAmong } = CHANNEL_VIEW;
  assert.deepStrictEqual(hitRanges("abcabc", ["bc", "ca"]), [[1, 6]], "overlapping hits were not joined");
  // A character whose lower case is longer maps back to where it stands in the text.
  assert.deepStrictEqual(textHits("İx", ["x"]), [[1, 2]]);
  const body = node("div", [node("p", ["one ", node("em", ["two"])]), node("p", ["three"])]);
  assert.deepStrictEqual(textRunsOf(body).map((run) => run.map(({ node: piece }) => piece.textContent)), [["one ", "two"], ["three"]]);
  const row = { children: [
    { className: "meta", children: [{ className: "msg-author", children: [] }] },
    { className: "msg-text", children: [{ tagName: "A", children: [] }, { tagName: "P", children: [{ tagName: "A", children: [] }] }] },
  ] };
  const { parts, author } = findableParts(row);
  assert.equal(parts.length, 1);
  assert.equal(author.className, "msg-author");
  assert.equal(anchorsAmong(parts).length, 2);
});

test("`#624 voice-page-modularity`: a drawn row read back, from the module alone", () => {
  const { idsOf, rowMessages, rowSentMs, shownRowFor, standingRow, authorLabel, isMessageRow } = CHANNEL_VIEW;
  const row = (attrs, extra = {}) => ({ getAttribute: (name) => (name in attrs ? attrs[name] : null), className: "", hidden: false, ...extra });
  assert.deepStrictEqual(idsOf(row({ "data-ids": "1 2  3" })), ["1", "2", "3"]);
  assert.deepStrictEqual([idsOf(null), rowMessages(null)], [[], []]);
  assert.equal(rowSentMs(row({}, { messages: [{ timestamp: "2026-10-12T00:00:00Z" }] })), Date.parse("2026-10-12T00:00:00Z"));
  assert.equal(authorLabel(row({ "data-author": "Ada", "data-author-bot": "true" })), "Ada (bot)");
  assert.equal(isMessageRow(row({ "data-search": "" })), true);
  // A member of a collapsed run stands for its run's head row, which is shown unless hidden.
  const head = row({ "data-read-run": "head" });
  const member = row({ "data-read-run": "member" });
  const parent = { children: [head, member] };
  member.parentNode = parent;
  assert.equal(shownRowFor(member), head);
  assert.equal(standingRow(member), head);
  head.hidden = true;
  assert.equal(standingRow(member), null);
});

test("`#624 voice-page-modularity`: a drawn body's text, and a card's body cut into units, from the module alone", () => {
  const { renderedText, cardUnits, tableShape, cardStubText, cardMarkTarget } = CHANNEL_VIEW;
  // Stand-in nodes as `node` makes them, with nodeType 1 children.
  const body = node("div", [node("p", ["Plan ", node("strong", ["now"])]), node("ul", [node("li", ["one"]), node("li", ["two"])]),
    node("table", [node("tr", [node("th", ["a"]), node("th", ["b"])]), node("tr", [node("td", ["1"]), node("td", ["2"])])])]);
  // A line end at each block's edge and each row; a cell is not a block, so a row's cells run together.
  assert.equal(renderedText(body), "Plan now\none\ntwo\nab\n12");
  const units = cardUnits(body);
  // The paragraph, each item of the list, and the table whole.
  assert.deepStrictEqual(units.map(({ lines, mark, whole }) => [lines, mark, whole]), [[1, 0, false], [1, 0, false], [1, 0, false], [2, 1, true]]);
  assert.deepStrictEqual(tableShape(body.childNodes[2]), { rows: 2, columns: 2 });
  assert.equal(cardStubText(body.childNodes[2]), "Table (2 columns × 2 rows)");
  assert.equal(cardMarkTarget(body, false).tagName, "P");
  assert.equal(cardMarkTarget(body, true), null, "a mark went after a table, which has no line of words to end");
});

test("`#624 voice-page-modularity`: the links between Main's roots and their cards, from the module alone", () => {
  const { laneOrder, linkAt, rowLinkY, pointerOn, LINK_ROW_INSET_PX } = CHANNEL_VIEW;
  const link = (name, from, to) => ({ name, from: { y: from }, to: { y: to } });
  // Rising first, the higher root further left; then falling, the higher root further right.
  assert.deepStrictEqual(laneOrder([link("f1", 10, 50), link("r1", 80, 20), link("f2", 30, 60), link("r2", 40, 5)]).map(({ name }) => name),
    ["r2", "r1", "f2", "f1"]);
  assert.deepStrictEqual([linkAt(10.3, 0), linkAt(10.8, 0.1)], [10.5, 10.5]);
  assert.equal(rowLinkY({}, { top: 100, height: 60, bottom: 160 }), 100 + LINK_ROW_INSET_PX);
  assert.equal(pointerOn({ matches: () => { throw new Error("no :hover here"); } }), false);
  assert.equal(pointerOn(null), false);
});

test("`#624 voice-page-modularity`: where a gathered reply's stack hangs, and the circle's lift, from the module alone", () => {
  const { stackUnder, setMarkerLift } = CHANNEL_VIEW;
  const attrs = (map) => ({ getAttribute: (name) => map.get(name) ?? null, hasAttribute: (name) => map.has(name),
    setAttribute: (name, value) => map.set(name, value), removeAttribute: (name) => map.delete(name), map });
  assert.deepStrictEqual([
    stackUnder(attrs(new Map([["data-who", "me"], ["data-is-reply", "true"]]))),
    stackUnder(attrs(new Map([["data-who", "coder"]]))),
    stackUnder(attrs(new Map([["data-who", "someone"]]))),
  ], ["me-reply", "coder", "third"]);
  const row = attrs(new Map());
  setMarkerLift(row, true);
  assert.equal(row.map.get("data-reply-lift"), "true");
  setMarkerLift(row, false);
  assert.equal(row.map.has("data-reply-lift"), false);
});

test("`#624 voice-page-modularity`: a card's layout marks and what it stands for in a run, from the module alone", () => {
  const { markCardLayout, cardRunIds, cardGapTally } = CHANNEL_VIEW;
  const marks = new Set();
  const row = { hasAttribute: (name) => marks.has(name), toggleAttribute: (name, on) => (on ? marks.add(name) : marks.delete(name)) };
  markCardLayout(row, "pending", { whole: true });
  assert.deepStrictEqual([...marks].sort(), ["data-card-clamp", "data-summary-pending"]);
  markCardLayout(row, "split");
  assert.deepStrictEqual([...marks], ["data-split-card"]);
  const card = { hasAttribute: (name) => name === "data-card", getAttribute: () => "spaces/A/t" };
  assert.deepStrictEqual(cardRunIds(card), ["card:spaces/A/t"]);
  assert.deepStrictEqual(cardGapTally({ head: { cardMessages: 4, cardMessagesExact: false }, card: true }),
    { messages: 4, threads: 1, exact: false, onlyCards: true });
});

test("`#624 voice-page-modularity`: a row's tap folds it, or reads it aloud or jumps the reading in reading mode, and a gesture's claim on the click is let go once", () => {
  const { createRowGestures, HOLD_MS, SWIPE_COMMIT_PX, SWIPE_START_PX } = CHANNEL_VIEW;
  assert.deepStrictEqual([SWIPE_START_PX, SWIPE_COMMIT_PX, HOLD_MS], [12, 90, 450]);
  const did = [];
  let reading = false;
  let playing = null;
  const gestures = createRowGestures({
    inThisColumn: (fn) => fn, showingLinks: () => false, preparedBlocksOf: () => null,
    readingMode: () => reading, nowPlaying: () => playing, jumpReading: (index) => did.push(["jump", index]),
    readAloud: (ids) => did.push(["read", ids]), idsOf: () => ["7"], toggleDetails: () => did.push(["details"]),
    swiped: () => did.push(["swiped"]),
  });
  const row = { getAttribute: (name) => (name === "data-id" ? "7" : null) };
  const fold = { click: () => did.push(["fold"]) };
  gestures.actOnRow(row, fold);
  reading = true;
  gestures.actOnRow(row, fold);
  playing = { id: "7", segments: [{ part: 0, block: 0 }, { part: 0, block: 1 }], segment: 0 };
  gestures.actOnRow(row, fold, { part: 0, block: 1 });
  gestures.actOnRow(row, fold, { part: 0, block: 0 });
  assert.deepStrictEqual(did, [["fold"], ["read", ["7"]], ["jump", 1], ["read", ["7"]]]);
  assert.equal(gestures.takeClaimedClick(), false);
  gestures.claimClick();
  assert.equal(gestures.takeClaimedClick(), true);
  assert.equal(gestures.takeClaimedClick(), false, "a claim was let go twice");
});

test("`#624 voice-page-modularity`: a pull past the top arms after PULL_ARM_PX and refreshes on release; a sideways drag never does", async () => {
  const { createPullToRefresh, PULL_ARM_PX, PULL_LABELS } = CHANNEL_VIEW;
  const affordance = { hidden: true, attrs: {}, style: { setProperty() {} }, textContent: "",
    setAttribute(name, value) { this.attrs[name] = value; }, getAttribute(name) { return this.attrs[name] ?? null; } };
  const area = { scrollTop: 0 };
  const read = [];
  const pull = createPullToRefresh({
    byId: () => affordance, scrollArea: () => area, onChannelList: () => true, inChannelView: () => true,
    atBottom: () => false, fetchInFlight: () => false, olderInFlight: () => false, takeDeferredOlder: () => read.push("older"),
    undeferOlder: () => {}, loadDiscord: async (options) => { read.push(options.reason); return true; }, newestId: () => null,
    setStatus: (text) => read.push(text), channelContextKey: () => "C", freshness: () => ({ freshness: "fresh", freshAt: 0 }),
    renderFreshness: () => {},
  });
  const touch = (x, y) => ({ touches: [{ clientX: x, clientY: y }], target: null });
  pull.pullStart(touch(10, 100));
  assert.equal(pull.fingerDown(), true);
  pull.pullMove(touch(10, 100 + PULL_ARM_PX - 1));
  assert.equal(affordance.textContent, PULL_LABELS.pull);
  pull.pullMove(touch(10, 100 + PULL_ARM_PX));
  assert.equal(affordance.textContent, PULL_LABELS.armed);
  await pull.pullEnd();
  assert.equal(pull.fingerDown(), false);
  assert.deepStrictEqual(read, ["pull", "refreshed — nothing new since the last read."]);
  // Mostly sideways: refused for the rest of the touch, and letting go reads nothing.
  read.length = 0;
  pull.pullStart(touch(10, 100));
  pull.pullMove(touch(200, 130));
  pull.pullMove(touch(200, 100 + PULL_ARM_PX * 2));
  await pull.pullEnd();
  assert.deepStrictEqual(read, ["older"], "a sideways drag refreshed");
});

test("`#624 voice-page-modularity`: the author filter's rows, button and chip, from the module alone", () => {
  const { authorPasses, rowIsMine, createAuthorFilter, AUTHOR_CHIP_MS } = CHANNEL_VIEW;
  const row = (attrs, className = "") => ({ className, getAttribute: (name) => attrs[name] ?? null });
  const mine = row({ "data-who": "me", "data-search": "" });
  const sending = row({ "data-search": "" }, "msg mine");
  const theirs = row({ "data-who": "coder", "data-search": "" });
  const notice = row({});
  const card = row({ "data-search": "", "data-who": "me" }, "thread-card");
  assert.deepStrictEqual([mine, sending, theirs].map(rowIsMine), [true, true, false]);
  assert.deepStrictEqual([mine, theirs, notice, card].map((one) => authorPasses(one, "everyone")), [true, true, true, true]);
  assert.deepStrictEqual([mine, sending, theirs, notice, card].map((one) => authorPasses(one, "mine")), [true, true, false, false, false]);
  assert.deepStrictEqual([mine, theirs, notice, card].map((one) => authorPasses(one, "theirs")), [false, true, false, false]);
  const element = () => {
    const attrs = new Map();
    return { attrs, hidden: true, className: "author-chip", textContent: "",
      getAttribute: (name) => attrs.get(name) ?? null, setAttribute: (name, value) => attrs.set(name, String(value)) };
  };
  const elements = { "author-filter": element(), "author-filter-tip": element(), "author-filter-chip": element() };
  let open = false;
  const filter = createAuthorFilter({ lookup: (id) => elements[id], searchOpen: () => open });
  assert.deepStrictEqual([filter.chosen(), filter.inForce()], ["everyone", "everyone"]);
  filter.set("mine");
  assert.equal(filter.inForce(), "everyone", "a filter in force with the bar shut");
  open = true;
  assert.equal(filter.inForce(), "mine");
  const button = elements["author-filter"].attrs;
  assert.deepStrictEqual([button.get("data-author"), button.get("aria-pressed"), button.get("aria-describedby")],
    ["mine", "true", "author-filter-tip"]);
  assert.equal(elements["author-filter-tip"].textContent, button.get("title"));
  const realTimeout = globalThis.setTimeout;
  const timers = [];
  globalThis.setTimeout = (run, ms) => { timers.push({ run, ms }); return timers.length; };
  try {
    filter.showChip();
    const chip = elements["author-filter-chip"];
    assert.deepStrictEqual([chip.hidden, chip.textContent, timers[0].ms], [false, "My messages", AUTHOR_CHIP_MS]);
    timers[0].run();
    assert.equal(chip.className, "author-chip author-chip-out");
    timers[1].run();
    assert.deepStrictEqual([chip.hidden, chip.className], [true, "author-chip"]);
  } finally {
    globalThis.setTimeout = realTimeout;
  }
});

test("`#624 voice-page-modularity`: a card's neighbours, whether it stayed beside one, and two places compared, from the module alone", () => {
  const { rowNeighbours, neighbourStayed, sameCardPlace } = CHANNEL_VIEW;
  const card = (id) => ({ getAttribute: (name) => (name === "data-id" ? id : null) });
  const was = rowNeighbours(["a", "b", "c", "d"].map(card));
  assert.deepStrictEqual(was.get("a"), { prev: null, next: "b" });
  assert.deepStrictEqual(was.get("c"), { prev: "b", next: "d" });
  // "b" re-sorted to the foot: it stands beside neither neighbour; "c" keeps "d"; "e" was never noted.
  const now = rowNeighbours(["a", "c", "d", "b", "e"].map(card));
  assert.equal(neighbourStayed("b", now, was), false);
  assert.equal(neighbourStayed("c", now, was), true);
  assert.equal(neighbourStayed("e", now, was), true, "a card whose neighbours were not noted did not stay");
  assert.equal(neighbourStayed("z", now, was), false, "a card not drawn stayed");
  assert.equal(sameCardPlace({ newest: true, id: null, offset: 0 }, { newest: true, id: "x", offset: 9 }), true);
  assert.equal(sameCardPlace({ newest: false, id: "a", offset: 10 }, { newest: false, id: "a", offset: 10.8 }), true);
  assert.equal(sameCardPlace({ newest: false, id: "a", offset: 10 }, { newest: false, id: "a", offset: 12 }), false);
  assert.equal(sameCardPlace(null, { newest: true, id: null, offset: 0 }), false);
});

test("`#624 voice-page-modularity`: what the reader used last, said on the root, and a mouse really moving, from the module alone", () => {
  const { createInputKinds } = CHANNEL_VIEW;
  const attrs = new Map();
  const root = { getAttribute: (n) => attrs.get(n) ?? null, setAttribute: (n, v) => attrs.set(n, v),
    hasAttribute: (n) => attrs.has(n), removeAttribute: (n) => attrs.delete(n) };
  const input = createInputKinds({ root: () => root });
  assert.deepStrictEqual([input.kind(), input.drawnBy(), input.mouseAt()], ["", false, null]);
  input.keys();
  assert.deepStrictEqual([input.kind(), input.drawnBy(), attrs.get("data-input")], ["keys", true, "keys"]);
  // The first pointermove while the keys are in use counts only if it says it moved.
  assert.equal(input.mouseMoved({ pointerType: "mouse", clientX: 5, clientY: 5, movementX: 0, movementY: 0 }), false);
  assert.equal(input.mouseMoved({ pointerType: "mouse", clientX: 5, clientY: 5 }), false, "the same place counted as a move");
  assert.equal(input.mouseMoved({ pointerType: "mouse", clientX: 6, clientY: 5 }), true);
  assert.equal(input.mouseMoved({ pointerType: "pen", clientX: 9, clientY: 9 }), false, "a pen counted as a mouse");
  assert.deepStrictEqual(input.mouseAt(), { x: 6, y: 5 });
  input.mouse();
  assert.deepStrictEqual([input.kind(), attrs.has("data-input")], ["mouse", false]);
  input.touch();
  assert.deepStrictEqual([input.kind(), input.drawnBy(), attrs.get("data-input")], ["touch", false, "touch"]);
  const fresh = createInputKinds({ root: () => root });
  assert.equal(fresh.mouseMoved({ pointerType: "mouse", clientX: 1, clientY: 1 }), true, "the first move before the keys did not count");
});

test("`#624 voice-page-modularity`: thread colours are remembered per channel, the server's win, and a new one keeps its distance", async () => {
  const { createThreadHues, THREAD_HUES_KEY, THREAD_HUES_SEEDED_KEY } = CHANNEL_VIEW;
  const store = new Map();
  let channel = "C1";
  const posts = [];
  const make = () => createThreadHues({
    storage: { getItem: (key) => store.get(key) ?? null, setItem: (key, value) => store.set(key, value), removeItem: (key) => store.delete(key) },
    now: () => 1000,
    channelRecord: (id) => (id === "C1" ? { provider: "slack" } : undefined),
    selected: () => channel,
    writeToken: () => true,
    held: () => ({ channel, threads: [], messages: [] }),
    timeOf: () => NaN,
    threadOf: () => null,
    post: async (where, hues) => { posts.push([where, hues]); return { hues: { T1: 17 } }; },
  });
  const turn = () => new Promise((resolve) => setImmediate(resolve));
  const hues = make();
  const first = hues.hue("T1");
  const second = hues.hue("T2");
  assert.equal(first, 210, "the first thread on an empty wheel");
  assert.ok(Math.min(Math.abs(first - second), 360 - Math.abs(first - second)) >= 45, "a new thread keeps its distance");
  assert.equal(hues.hue("T1"), first, "a thread keeps its colour");
  await turn();
  const scope = JSON.stringify(["slack", "C1"]);
  assert.deepStrictEqual(JSON.parse(store.get(THREAD_HUES_KEY)).channels[scope], { T1: [first, 1000], T2: [second, 1000] });
  const again = make();
  again.restore("C1");
  assert.equal(again.hue("T2"), second, "a reload puts the colours back");
  again.noteServerIn([{ thread: { id: "T2", hue: 33 } }], [], "C1");
  assert.equal(again.hue("T2"), 33, "the server's colour wins");
  again.noteServerIn([{ thread: { id: "T2", hue: 99 } }], [], "C1");
  assert.equal(again.hue("T2"), 33, "and is never recoloured");
  const seeding = make();
  await seeding.seed("C1");
  await seeding.seed("C1");
  assert.equal(posts.length, 1, "colours are offered once a load");
  assert.equal(posts[0][0], "C1");
  assert.ok(JSON.parse(store.get(THREAD_HUES_SEEDED_KEY)).scopes[scope] !== undefined);
  await make().seed("C1");
  assert.equal(posts.length, 1, "a scope the server took is not offered again");
  assert.equal(seeding.hue("T1"), 17, "the answer's colours are adopted");
  store.set(THREAD_HUES_KEY, JSON.stringify({ v: 2, channels: {} }));
  const other = make();
  channel = "C2";
  other.hue("T9");
  await turn();
  assert.equal(JSON.parse(store.get(THREAD_HUES_KEY)).v, 2, "another version's memory is not overwritten");
});

test("`#624 voice-page-modularity`: pins are read only for a revision not held, changed at once, rolled back where refused, and said", async () => {
  const { createPinSync } = CHANNEL_VIEW;
  const { createPins } = await moduleForTests("src/core/annotations/index.ts");
  const pins = createPins();
  const said = [];
  const reads = [];
  const writes = [];
  let drawn = 0;
  let refuse = null;
  let list = { channel_id: "C1", revision: 3, limit: 50, pins: [] };
  const guarded = [];
  const sync = createPinSync({
    captureCredential: () => () => true,
    pins,
    channel: () => "C1",
    forget: (channel) => pins.forget(channel),
    read: async (channel) => { reads.push(channel); return list; },
    write: async (channel, id, request) => {
      writes.push([id, request === null ? "DELETE" : "PUT"]);
      if (refuse) throw refuse;
      const pin = request ? { message_id: id, ...request(), content_html: "", truncated: false, pinned_at_ms: 1 } : null;
      list = { ...list, revision: list.revision + 1, pins: pin ? [...list.pins, pin] : list.pins.filter((one) => one.message_id !== id) };
      return { revision: list.revision, pin, unpinned: [] };
    },
    drawn: () => { drawn += 1; },
    guard: (run) => { guarded.push(run()); },
    online: () => true,
    status: (text) => said.push(text),
    // `#3471`: asked of the channel the pin went to, not of the deployment.
    service: (channel) => channel === "C1" ? "Slack" : "the wrong service",
    now: () => 1000,
  });
  sync.noteRevision(3);
  await Promise.all(guarded);
  assert.deepStrictEqual(reads, ["C1"], "a revision not held is read");
  sync.noteRevision(3);
  assert.equal(guarded.length, 1, "the revision held is not read again");
  const message = { id: "M1", author: "Ada", author_id: "U1", content: "hello", timestamp: "2026-11-02T00:00:00Z" };
  await sync.toggle([message]);
  await Promise.all(guarded);
  assert.deepStrictEqual(writes, [["M1", "PUT"]]);
  assert.deepStrictEqual(reads, ["C1", "C1"], "a revision moved by the change is read again");
  assert.equal(pins.isPinned("C1", "M1"), true);
  assert.equal(said.at(-1), "Pinned here, not in Slack.");
  refuse = { detail: "the store is full" };
  await sync.toggle([message]);
  assert.equal(pins.isPinned("C1", "M1"), true, "a refused unpin is rolled back");
  assert.equal(said.at(-1), "That message was not unpinned: the store is full");
  assert.ok(drawn >= 3);
  const kept = sync.kept({ message_id: "M9", author: "Bo", author_id: "U2", author_is_bot: false, content: "cut", content_html: "",
    truncated: true, timestamp: "t", thread_id: "T1", thread_root: false, pinned_at_ms: 1 }, "C1");
  assert.equal(kept.content, "cut…", "a shortened snapshot says so");
  assert.equal(kept.thread.id, "T1");
  assert.equal(sync.isKept(kept), true);
  assert.equal(sync.isKept(message), false);
  assert.equal(sync.isKept("M9"), false);
});

test("`#624 voice-page-modularity`: the rooms past the right column's foot open from a rested foot, are the foot while open, and close behind the reader", () => {
  const { createFootRooms, OVERSCROLL_REST_MS, OVERSCROLL_IDLE_MS } = CHANNEL_VIEW;
  const box = (top) => ({ style: { height: "" }, getBoundingClientRect: () => ({ top: top(), height: 0 }), getClientRects: () => [{}] });
  const rows = 1000;
  const area = {
    clientHeight: 400, clientTop: 0, scrollTop: 600,
    get scrollHeight() { return rows + (Number.parseFloat(overscrollBox.style.height) || 0) + (Number.parseFloat(overextendBox.style.height) || 0); },
    getBoundingClientRect: () => ({ top: 0 }),
  };
  const overscrollBox = box(() => rows - area.scrollTop);
  const overextendBox = box(() => rows + (Number.parseFloat(overscrollBox.style.height) || 0) - area.scrollTop);
  const card = { hasAttribute: () => false, getBoundingClientRect: () => ({ top: rows - 100 - area.scrollTop, height: 100 }) };
  const timers = [];
  let context = "c1";
  const filterHold = { hold: "held" };
  const jumps = [];
  const footCalls = [];
  let mainFollow = null;
  let follows = true;
  let heldRow = null;
  let quickHolds = false;
  let heldTop = 100;
  const stillRow = { getBoundingClientRect: () => ({ top: heldTop, bottom: heldTop + 50, height: 50 }) };
  const roomDeps = {
    el: () => ({ children: [] }), leftEl: () => ({ children: [card] }),
    layoutColumns: () => true, layoutThreadList: () => false,
    screens: () => ({ screen: () => "main", view: () => "discord" }),
    sideMode: () => "cards", readMode: () => "show",
    sideContext: () => [context, false, ""], inSideColumn: (act) => act(),
    shownChannelList: () => ({ children: [] }),
    toPosition: (area, top) => { area.scrollTop = top; },
    finishPackSlide: () => {}, cardRow: () => stillRow, rowShown: () => true,
    itemAfterBlock: () => null, slideKey: () => "k", slideIntoPlace: () => {},
  };
  const rooms = createFootRooms({
    clock: { setTimeout: (run, ms) => { timers.push({ run, ms }); return timers.length; }, clearTimeout: (h) => { timers[h - 1] = null; } },
    side: () => area, overscrollBox: () => overscrollBox, overextendBox: () => overextendBox,
    sideUp: () => true, ...roomDeps,
    paddingBottom: () => 0, pageStep: () => 360,
    bottomSlack: 24, followRestPx: 12,
    el: () => area, filterState: () => filterHold, setJumpNewest: (wanted) => jumps.push(wanted),
    mainFollowState: () => (mainFollow === null ? null : () => mainFollow), followsNewest: () => follows,
    heldFilterRow: () => heldRow, quickReplyHolds: () => quickHolds,
    toFoot: (area) => { footCalls.push(area); area.scrollTop = area.scrollHeight; }, nudge: (area, delta) => { area.scrollTop += delta; }, wheelBy: (area, px) => { area.scrollTop += px; },
  });
  assert.equal(rooms.footGap(area), 0, "at the foot");
  rooms.scrolled(1000);
  rooms.wheel({ timeStamp: 1000 + OVERSCROLL_REST_MS - 1, deltaY: 100, deltaMode: 0, ctrlKey: false });
  assert.equal(rooms.overscrollRoom(area), 0, "a turn that may have brought the reader to the foot opens nothing");
  rooms.wheel({ timeStamp: 1000 + 3 * OVERSCROLL_REST_MS, deltaY: 100, deltaMode: 0, ctrlKey: false });
  assert.equal(rooms.overscrollRoom(area), 100, "the last card's top can come to the middle: 200 less the 100 it stands above the end");
  assert.equal(area.scrollTop, 700, "the turn that opened it is scrolled into it");
  assert.equal(rooms.footGap(area), -100, "in the room, the foot is above");
  assert.equal(rooms.footTop(area), 600);
  assert.equal(timers.at(-1).ms, OVERSCROLL_IDLE_MS);
  rooms.followFoot(area);
  assert.equal(area.scrollTop, 700, "a follower in the room stays where they are");
  context = "c2";
  assert.equal(rooms.overscrollRoom(area), 0, "a room left open over something else closes as it is measured");
  assert.equal(overscrollBox.style.height, "");
  area.scrollTop = 600;
  rooms.sizeOverextend(area, 650);
  assert.equal(rooms.overextendRoom(area), 50, "a card held 50px past the foot gets 50px of room");
  area.scrollTop = 620;
  rooms.fitOverextend(area);
  assert.equal(rooms.overextendRoom(area), 20, "going up takes the room from under the reader");
  rooms.toFoot(area);
  assert.equal(rooms.overextendRoom(area), 0);
  assert.equal(area.scrollTop, rows, "to the foot");
  // A card packed where it stands is held on its screen line, past the foot where
  // that takes room held for it (`keepingCardStill`, #459).
  assert.equal(rooms.keepingCardStill("T1", () => { heldTop = 80; }), true, "the card was not held");
  assert.equal(area.scrollTop, 980, "the reader was not put back with the card on its line");
  assert.equal(rooms.overextendRoom(area), 380, "the room held for the card is not the room it takes");
  // The transcript pair and the chips' follow, from the same owner: at the foot within
  // the slack, a deliberate go to the newest clears the filter hold and the jump, and
  // the chips may follow only a reader the follow state or the slack says is following.
  assert.equal(rooms.atBottom(area), true, "a reader in the room past the foot is not on the newest line");
  area.scrollTop = 590;
  assert.equal(rooms.atBottom(area), true, "within the slack of the foot is not at the newest line");
  assert.equal(rooms.atBottom(area, 5), false, "a named slack smaller than the gap counts as at the newest line");
  area.scrollTop = 0;
  assert.equal(rooms.atBottom(area), false, "up the list reads as at the newest line");
  area.scrollTop = 600;
  assert.equal(rooms.atBottom(area), true, "at the foot is not read as at the newest line");
  const feetBefore = footCalls.length;
  rooms.scrollToNewest();
  assert.equal(footCalls.length, feetBefore + 1, "going to the newest did not follow the foot");
  assert.equal(filterHold.hold, null, "going to the newest did not let the filter hold go");
  assert.deepStrictEqual(jumps, [false], "going to the newest did not put the jump away");
  assert.equal(rooms.chipsFollowFoot(area), true, "before the keepers mount the re-derived follow does not answer");
  follows = false;
  assert.equal(rooms.chipsFollowFoot(area), false, "a reader not following was followed by the chips");
  mainFollow = false;
  assert.equal(rooms.chipsFollowFoot(area), true, "a reader at the foot within the rest room does not count as following");
  area.scrollTop = 580;
  mainFollow = true;
  assert.equal(rooms.chipsFollowFoot(area), true, "the keeper's following state does not answer for the chips");
  mainFollow = false;
  assert.equal(rooms.chipsFollowFoot(area), false, "past the rest room counts as following");
  heldRow = "row";
  assert.equal(rooms.chipsFollowFoot(area), false, "a filter's hold did not veto the chips");
  heldRow = null;
  quickHolds = true;
  assert.equal(rooms.chipsFollowFoot(area), false, "a quick reply's hold did not veto the chips");
  // `#1144 scrollback-typing-jump`: the keyboard's room under a composer at the foot is no part of
  // the rows' foot: resting on the keys is at it, and up from it is measured without the room.
  const mainArea = { clientHeight: 400, clientTop: 0, scrollTop: 880, scrollHeight: 1400, getBoundingClientRect: () => ({ top: 0 }) };
  const mainRooms = createFootRooms({
    clock: { setTimeout: () => 0, clearTimeout: () => {} },
    side: () => area, overscrollBox: () => overscrollBox, overextendBox: () => overextendBox,
    sideUp: () => true, ...roomDeps,
    paddingBottom: () => 0, pageStep: () => 360,
    bottomSlack: 24, followRestPx: 12,
    el: () => area, filterState: () => filterHold, setJumpNewest: (wanted) => jumps.push(wanted),
    mainFollowState: () => (mainFollow === null ? null : () => mainFollow), followsNewest: () => follows,
    heldFilterRow: () => heldRow, quickReplyHolds: () => quickHolds,
    toFoot: (area) => { area.scrollTop = area.scrollHeight; }, nudge: (area, delta) => { area.scrollTop += delta; }, wheelBy: (area, px) => { area.scrollTop += px; },
    keyboardRoom: (one) => (one === mainArea ? 120 : 0),
  });
  assert.equal(mainRooms.footTop(mainArea), 880, "the rows' foot leaves the keyboard's room out");
  assert.equal(mainRooms.footGap(mainArea), 0, "resting on the composer over the keys is at the rows' foot");
  mainArea.scrollTop = 800;
  assert.equal(mainRooms.footGap(mainArea), 80, "scrolled up is measured from the rows' foot, room or none");
});

test("`#624 voice-page-modularity`: a packed card's gap holds and closes by sliding what is below it on the screen, and ends at once", () => {
  const { createPackSlides } = CHANNEL_VIEW;
  const item = (attrs, top, height = 50) => {
    const map = new Map(Object.entries(attrs));
    const node = {
      tagName: "LI", id: "", hidden: false, className: "", played: [],
      getAttribute: (name) => (map.has(name) ? map.get(name) : null),
      hasAttribute: (name) => map.has(name),
      setAttribute: (name, value) => map.set(name, value),
      removeAttribute: (name) => map.delete(name),
      getBoundingClientRect: () => ({ top: top(), bottom: top() + height }),
      getClientRects: () => [{}],
      animate: (frames, options) => {
        const listeners = {};
        const motion = { frames, options, addEventListener: (type, run) => { listeners[type] = run; }, finish: () => listeners.finish() };
        node.played.push(motion);
        return motion;
      },
    };
    return node;
  };
  let shiftUp = 0;
  const card = item({ "data-card": "", "data-id": "T1" }, () => 0);
  const below = item({ "data-card": "", "data-id": "T2" }, () => 60 - shiftUp);
  const offscreen = item({ "data-card": "", "data-id": "T3" }, () => 2000);
  const cards = { children: [card, below, offscreen] };
  const list = { children: [cards] };
  const area = { clientHeight: 500, getBoundingClientRect: () => ({ top: 0, bottom: 500, height: 500 }) };
  const slides = createPackSlides({
    cards: () => cards, list: () => list, area: () => area,
    motionMs: (name) => (name === "--pack-slide" ? 200 : 100), replyDocked: () => false, hidden: () => false,
  });
  assert.equal(slides.itemAfterBlock(card), below);
  const was = { key: slides.slideKey(below), top: 160 };
  slides.slideIntoPlace(card, was);
  assert.equal(below.played.length, 1, "what is below on the screen slides");
  assert.equal(offscreen.played.length, 0, "what is off the screen does not");
  assert.equal(below.played[0].options.duration, 300, "packed: the gap holds, then closes");
  assert.equal(below.played[0].frames[0].transform, "translateY(100px)");
  assert.equal(card.hasAttribute("data-slide-over"), true, "the card is drawn over what slides");
  slides.finishPackSlide();
  assert.equal(card.hasAttribute("data-slide-over"), false, "ended at once, drawn in the list's order again");
  slides.slideIntoPlace(card, { key: "another item", top: 160 });
  assert.equal(below.played.length, 1, "an item that is not the one measured before moves nothing");
});

test("`#624 voice-page-modularity`: the reader is left on the message their eye was on across a change, followed only from the newest line", () => {
  const { createScrollKeeping } = CHANNEL_VIEW;
  let shift = 0;
  const row = (id, top) => ({ id, parentNode: {}, getAttribute: () => null, getBoundingClientRect: () => ({ top: top + shift, bottom: top + shift + 40 }) });
  const rows = [row("a", -80), row("b", -40), row("c", 0), row("d", 40)];
  const log = { id: "discord-log", children: rows };
  const area = { scrollTop: 300, getBoundingClientRect: () => ({ top: 0 }) };
  const chip = { hidden: true, getBoundingClientRect: () => ({ top: 0 }) };
  const els = { "discord-log": log, "pinned-log": { id: "pinned-log", children: [] }, "scroll-area": area, "load-older": chip, transcript: { children: [] } };
  let bottom = false;
  const calls = [];
  const keep = createScrollKeeping({
    el: (id) => els[id], onMain: () => true, currentView: () => "discord", channelView: () => "main", pinnedOnly: () => false,
    heldFilterRow: () => null, searchWalk: () => null, atBottom: () => bottom,
    scrollToNewest: () => calls.push("newest"), renderJumpNewest: () => calls.push("jump"),
    setJumpNewest: (on, view, turns) => calls.push(["chip", view, turns]),
  });
  assert.equal(keep.visibleList(), log);
  assert.equal(keep.scrollAnchor(area), rows[2], "the first row not scrolled off the top");
  keep.preservingScroll(() => { shift = 25; });
  assert.equal(area.scrollTop, 325, "a change above moved the row down 25px, and the reader with it");
  assert.deepStrictEqual(calls, ["jump"]);
  bottom = true;
  keep.preservingScroll(() => {});
  assert.equal(calls.at(-1), "newest", "a reader on the newest line follows it");
  keep.followIfPinned(false, 2);
  assert.deepStrictEqual(calls.at(-1), ["chip", "voice", 2], "a reader scrolled away is told, not moved");
  keep.followIfPinned(true, 1, "voice");
  assert.deepStrictEqual(calls.at(-1), ["chip", "voice", 1], "a turn for a list not on screen raises its chip");
  // `#1209 selection-survives-updates`: a text selection in a row is kept across the rebuild and
  // put back after the reader is.
  const kept = { id: "b", start: 2, end: 5 };
  const order = [];
  const keep2 = createScrollKeeping({
    el: (id) => els[id], onMain: () => true, currentView: () => "discord", channelView: () => "main", pinnedOnly: () => false,
    heldFilterRow: () => null, searchWalk: () => null, atBottom: () => false,
    scrollToNewest: () => order.push("newest"), renderJumpNewest: () => order.push("jump"),
    setJumpNewest: () => {},
    selectionIn: () => { order.push("capture"); return kept; },
    restoreSelectionIn: (area2, sel) => order.push(["restore", sel]),
  });
  keep2.preservingScroll(() => order.push("mutate"));
  assert.deepStrictEqual(order, ["capture", "mutate", "jump", ["restore", kept]],
    "the selection was not kept across the change, or not put back after the reader");
  keep.followIfPinned(true, 1, "discord");
  assert.equal(calls.at(-1), "newest");
});

test("`#2354 two-column-search-replies-place-left-scroll`: growth the reader did not cause holds a reader at the foot by their row; an arrival, their own act or an untagged change still follows", () => {
  // Owner 370: a search re-render, server hits, summaries or a walk in the other column ("other")
  // never takes a reader on the newest line of a channel list down to the newest line; the row being
  // read keeps its top and the jump offers what came below, as an arrival already does (`#2230`).
  const { createScrollKeeping } = CHANNEL_VIEW;
  let shift = 0;
  let view = "discord";
  let channel = "main";
  let bottom = true;
  let writes = 0;
  let top = 300;
  const row = (id, at) => ({ id, parentNode: {}, getAttribute: () => null, getBoundingClientRect: () => ({ top: at + shift, bottom: at + shift + 40 }) });
  const rows = [row("a", -80), row("b", -40), row("c", 0), row("d", 40)];
  const log = { id: "discord-log", children: rows };
  const area = { getBoundingClientRect: () => ({ top: 0 }), scrollHeight: 1000, clientHeight: 700 };
  Object.defineProperty(area, "scrollTop", { get: () => top, set: (value) => { writes += 1; top = value; } });
  const chip = { hidden: true, getBoundingClientRect: () => ({ top: 0 }) };
  const els = { "discord-log": log, "pinned-log": { id: "pinned-log", children: [] }, "scroll-area": area, "load-older": chip, transcript: { children: [] } };
  const calls = [];
  const keep = createScrollKeeping({
    el: (id) => els[id], onMain: () => true, currentView: () => view, channelView: () => channel, pinnedOnly: () => false,
    heldFilterRow: () => null, searchWalk: () => null, atBottom: () => bottom,
    scrollToNewest: () => calls.push("newest"), renderJumpNewest: () => calls.push("jump"), setJumpNewest: () => {},
  });
  const grow = (above = 0) => () => { bottom = false; shift = above; };
  const reset = () => { bottom = true; shift = 0; top = 300; writes = 0; calls.length = 0; };
  // Growth below the row being read, for a cause that is not the reader's: nothing written, the jump offered.
  keep.preservingScroll(grow(), "other");
  assert.deepStrictEqual(calls, ["jump"], "a reader at the foot followed growth the reader did not cause");
  assert.equal(writes, 0, "holding a row nothing moved wrote a scroll");
  // Growth above it as well: the row is held by its top, where it was.
  reset();
  keep.preservingScroll(grow(25), "other");
  assert.equal(top, 325, "the row being read moved with growth above it");
  assert.deepStrictEqual(calls, ["jump"]);
  // Nothing grew: the reader is on the newest line as they were, and nothing is asked of the page.
  reset();
  keep.preservingScroll(() => {}, "other");
  assert.deepStrictEqual(calls, [], "a change that grew nothing still restored the reader");
  assert.equal(writes, 0);
  // An arrival, the reader's own act and a change that names no cause follow the newest line, as before.
  for (const cause of ["arrival", "reader-act", undefined]) {
    reset();
    keep.preservingScroll(grow(), cause);
    assert.deepStrictEqual(calls, ["newest"], `a change for ${String(cause)} did not follow the newest line`);
  }
  // The call transcript keeps its own following contract (`#431`).
  reset();
  view = "voice";
  keep.preservingScroll(grow(), "other");
  assert.deepStrictEqual(calls, ["newest"], "the transcript stopped following its newest line");
  // In a thread too, growth for another cause holds (owner 370); only the caller decides a cause.
  reset();
  view = "discord";
  channel = "thread";
  keep.preservingScroll(grow(), "other");
  assert.deepStrictEqual(calls, ["jump"], "growth in a thread followed the foot for a cause not the reader's");
});

test("`#2066 vibe-talk-page-freeze`: a hold that would move nothing writes no scroll at all", () => {
  const { createScrollKeeping } = CHANNEL_VIEW;
  let shift = 0;
  let writes = 0;
  let top = 300;
  const row = (id, at) => ({ id, parentNode: {}, getAttribute: () => null, getBoundingClientRect: () => ({ top: at + shift, bottom: at + shift + 40 }) });
  const rows = [row("a", -80), row("b", -40), row("c", 0), row("d", 40)];
  const log = { id: "discord-log", children: rows };
  const area = { getBoundingClientRect: () => ({ top: 0 }), scrollHeight: 5000, clientHeight: 500 };
  Object.defineProperty(area, "scrollTop", {
    get: () => top,
    set: (value) => { writes += 1; top = value; },
  });
  const chip = { hidden: true, getBoundingClientRect: () => ({ top: 0 }) };
  const els = { "discord-log": log, "pinned-log": { id: "pinned-log", children: [] }, "scroll-area": area, "load-older": chip, transcript: { children: [] } };
  const keep = createScrollKeeping({
    el: (id) => els[id], onMain: () => true, currentView: () => "discord", channelView: () => "main", pinnedOnly: () => false,
    heldFilterRow: () => null, searchWalk: () => null, atBottom: () => false,
    scrollToNewest: () => {}, renderJumpNewest: () => {}, setJumpNewest: () => {},
  });
  // A redraw that moved nothing: the owner's trace showed a same-value write here
  // on almost every frame. Zero writes, and the reader stays where they were.
  keep.holdingRows(() => {});
  assert.equal(writes, 0, "an unchanged hold wrote the scroll place it already had");
  assert.equal(top, 300);
  keep.preservingScroll(() => {});
  assert.equal(writes, 0, "an unchanged preserving write landed");
  // A change above still writes exactly once, by exactly the growth.
  keep.holdingRows(() => { shift = 25; });
  assert.equal(writes, 1, "a real change did not write exactly once");
  assert.equal(top, 325);
  // And a nudge of nothing (the reply landing's re-assert at a clamped foot) is no write.
  keep.nudge(area, 0);
  assert.equal(writes, 1, "a zero nudge wrote");
});

test("`#1880 vibe-talk-no-programmatic-scroll-after-user-scroll` x `#1880b`: a restore holds the anchor's screen place, compensating only the change's growth", () => {
  const { createScrollKeeping } = CHANNEL_VIEW;
  let shift = 0;
  const area = { scrollTop: 300, getBoundingClientRect: () => ({ top: 0 }),
    addEventListener: (type, fn) => { handlers[type] = fn; } };
  const handlers = {};
  // A row's screen top is its place in the list less the scroll, plus any growth
  // above it (`shift`), as the drawn page's boxes move.
  const row = (id, top) => ({ id, parentNode: {}, getAttribute: () => null,
    getBoundingClientRect: () => ({ top: top + shift - (area.scrollTop - 300), bottom: top + shift - (area.scrollTop - 300) + 40 }) });
  const rows = [row("a", -80), row("b", -40), row("c", 0), row("d", 40)];
  const log = { id: "discord-log", children: rows };
  const chip = { hidden: true, getBoundingClientRect: () => ({ top: 0 }) };
  const els = { "discord-log": log, "pinned-log": { id: "pinned-log", children: [] }, "scroll-area": area, "load-older": chip, transcript: { children: [] } };
  const keep = createScrollKeeping({
    el: (id) => els[id], onMain: () => true, currentView: () => "discord", channelView: () => "main", pinnedOnly: () => false,
    heldFilterRow: () => null, searchWalk: () => null, atBottom: () => false,
    scrollToNewest: () => { throw new Error("the newest line was followed over a scrolled reader"); },
    renderJumpNewest: () => {}, setJumpNewest: () => {},
  });
  // No reader input since the capture: the change above is held as before.
  keep.preservingScroll(() => { shift = 25; });
  assert.equal(area.scrollTop, 325, "with no reader input, the reader was not held on their message");
  assert.ok(Math.abs(rows[2].getBoundingClientRect().top - 0) <= 2, "the anchor's screen place moved with no reader input");
  // (the anchor is row c: the first row not scrolled off the top at the capture)
  shift = 0;
  area.scrollTop = 300;
  // The reader wheels up the thread while a live read is in flight, then the
  // change grows what is above their anchor by 150px: the anchor must stay at
  // the screen place the wheel left it (scrollTop rises by the growth), never
  // back at the capture's place.
  const mark = keep.captureScroll();
  handlers.wheel();
  area.scrollTop = 180;
  const chosen = rows[2].getBoundingClientRect().top;
  shift = 150;
  keep.restoreScroll(mark);
  assert.ok(Math.abs(rows[2].getBoundingClientRect().top - chosen) <= 2,
    `a restore moved the anchor off the reader's chosen place (${chosen} -> ${rows[2].getBoundingClientRect().top})`);
  assert.equal(area.scrollTop, 330, "scrollTop did not rise by the growth above (180 + 150)");
  // And a redraw hold captured before a touch compensates the same way.
  const mark2 = keep.captureScroll();
  handlers.touchstart();
  area.scrollTop = 200;
  const chosen2 = rows[2].getBoundingClientRect().top;
  keep.holdingRows(() => { shift = 190; });
  assert.ok(Math.abs(rows[2].getBoundingClientRect().top - chosen2) <= 2,
    "a redraw hold moved the anchor off the reader's chosen place");
});

// `#2507` guard (a): a channel list laid out in order, 40 px a row, its head at the area's top (100) less
// the scroll, plus 10 px; a row the page's filter hides takes no room and has no box (a zero rect, as the
// page's boxes have). m12 is a far search card standing across the top edge (70..110), its seam ("Messages
// not loaded", no message id) below it (110..150), then m13 (150..190).
function guardList({ last = 15 } = {}) {
  const area = { scrollTop: 500, getBoundingClientRect: () => ({ top: 100 }), addEventListener: () => {} };
  const log = { id: "discord-log", children: [] };
  const top = (row) => {
    let y = 90 - area.scrollTop;
    for (const one of log.children) {
      if (one === row) return y;
      if (!one.hiddenByFilter) y += 40;
    }
    return y;
  };
  const row = (id, hiddenByFilter = false, seamOf = null) => {
    const one = {
      id, hiddenByFilter, parentNode: log,
      get nextElementSibling() { return log.children[log.children.indexOf(one) + 1] || null; },
      getAttribute: (name) => (name === "data-id" ? (seamOf ? null : id) : name === "data-hit-seam" ? seamOf
        : name === "class" ? (one.hiddenByFilter ? "search-hidden" : "") : null),
      getBoundingClientRect: () => (one.hiddenByFilter ? { top: 0, bottom: 0 } : { top: top(one), bottom: top(one) + 40 }),
      getClientRects: () => (one.hiddenByFilter ? [] : [{}]),
    };
    return one;
  };
  for (let i = 0; i <= last; i += 1) {
    log.children.push(row(`m${i}`));
    if (i === 12) log.children.push(row("seam-m12", false, "m12"));
  }
  const els = { "discord-log": log, "pinned-log": { id: "pinned-log", children: [] }, "scroll-area": area,
    "load-older": { hidden: true, getBoundingClientRect: () => ({ top: 0 }) }, transcript: { children: [] } };
  const keep = CHANNEL_VIEW.createScrollKeeping({
    el: (id) => els[id], onMain: () => true, currentView: () => "discord", channelView: () => "main", pinnedOnly: () => false,
    heldFilterRow: () => null, searchWalk: () => null, atBottom: () => false,
    scrollToNewest: () => { throw new Error("the newest line was followed over a reader up the list"); },
    renderJumpNewest: () => {}, setJumpNewest: () => {},
  });
  // A landing replaces m12 with its message's real row, which the page's filter hides (a far card grown
  // under Links, review 7bb8): its seam and the rows below close up into its place.
  const replaceHidden = () => {
    const old = log.children[12];
    old.parentNode = null;
    log.children[12] = row("m12", true);
  };
  return { area, log, keep, replaceHidden, below: log.children[14] };
}

test("`#2507` guard (a): a held row that a redraw puts back hidden by the page's own filter is never measured; the row drawn below it is held at ITS own top", () => {
  const { area, keep, replaceHidden, below } = guardList();
  assert.equal(below.id, "m13");
  assert.equal(below.getBoundingClientRect().top, 150);
  keep.preservingScroll(replaceHidden);
  assert.notEqual(area.scrollTop, 430, "the keeper measured the hidden row's zero box and moved the list by the old row's top (review 7bb8)");
  assert.notEqual(area.scrollTop, 500, "the keeper held the hidden row's seam, which the placement after a growth takes away");
  assert.notEqual(area.scrollTop, 540, "the keeper moved the row below up to the hidden row's top (review F1): a row on screen moved");
  assert.equal(below.getBoundingClientRect().top, 150, "the row below the hidden one did not keep its own place (rule 370)");
  assert.equal(area.scrollTop, 460, "the list did not move by the hidden row's height alone, the seam and rows below standing still");
});

test("`#2507` guard (a), a redraw hold (holdingRows): the same row below is held at its own top", () => {
  const { area, keep, replaceHidden, below } = guardList();
  keep.holdingRows(replaceHidden);
  assert.equal(below.getBoundingClientRect().top, 150, "a redraw hold did not keep the row below the hidden one in place");
  assert.equal(area.scrollTop, 460);
});

test("`#2507` guard (a), review F3: an anchor that stays in the list and loses its box is not measured either", () => {
  const { area, log, keep, below } = guardList();
  keep.preservingScroll(() => { log.children[12].hiddenByFilter = true; });
  assert.equal(below.getBoundingClientRect().top, 150, "the row below a live anchor the filter now hides moved");
  assert.equal(area.scrollTop, 460);
});

test("`#2507` guard (a), review delta 1: the reader's own act (preservingCollapse) holds the row below a touched row that loses its box", () => {
  const { area, log, keep, below } = guardList();
  // m12 is touched below the list's head (its top 70 under a head at 60): its act holds it by its top
  // (preservingScrollAt), and the act's redraw leaves it with no box.
  keep.preservingCollapse(area, log.children[12], 60, 900, () => { log.children[12].hiddenByFilter = true; });
  assert.notEqual(area.scrollTop, 430, "the act measured the touched row's zero box and moved the list by its old top");
  assert.equal(below.getBoundingClientRect().top, 150, "the row below the touched row did not keep its own place");
  assert.equal(area.scrollTop, 460);
});

test("`#2507` guard (a): with nothing drawn below a boxless anchor, the list is left where it stands", () => {
  const { area, keep, replaceHidden } = guardList({ last: 12 });
  keep.preservingScroll(replaceHidden);
  assert.equal(area.scrollTop, 500, "a boxless anchor with nothing below it still moved the list");
});

test("`#3359` review: an anchor gone altogether takes the row drawn below it, at that row's own top", () => {
  const { area, log, keep, below } = guardList();
  assert.equal(below.getBoundingClientRect().top, 150);
  // Deleted, or a reply the view now standing doesn't draw: no node, and
  // no row put back for its message either. The guard used to return
  // before its row-below fallback here, so a shared scroller kept
  // whatever offset the other view had left in it.
  keep.preservingScroll(() => {
    log.children[12].parentNode = null;
    log.children.splice(12, 1);
  });
  assert.equal(below.getBoundingClientRect().top, 150,
    "the row below a missing anchor did not keep its own place");
  assert.equal(area.scrollTop, 460);
  // And a mark naming nothing standing says so, for a caller with a
  // wider place to fall back on.
  assert.equal(keep.restoreScroll({ pinned: false, anchor: null, anchorId: "gone", top: 0 }), false,
    "a mark with no row standing claimed the place");
});

test("`#2422 search-hits-vanish-after-redraw`: a redraw keeps the placed search results in time order, and drops one whose own row it now draws", () => {
  const { patchRows } = CHANNEL_VIEW;
  const list = {
    children: [],
    insertBefore(row, ref) {
      const at = this.children.indexOf(row);
      if (at >= 0) this.children.splice(at, 1);
      const to = ref ? this.children.indexOf(ref) : this.children.length;
      this.children.splice(to < 0 ? this.children.length : to, 0, row);
      row.parentNode = this;
      return row;
    },
    removeChild(row) {
      const at = this.children.indexOf(row);
      if (at >= 0) this.children.splice(at, 1);
      row.parentNode = null;
      return row;
    },
  };
  const at = (minute) => `2026-11-27T12:${String(minute).padStart(2, "0")}:00Z`;
  const message = (id, minute) => ({ id, timestamp: at(minute) });
  // A drawn row: a message row (`data-search`) standing for its messages.
  const rowFor = (messages) => ({
    messages,
    parentNode: null,
    getAttribute: (name) => (name === "data-ids" ? messages.map((m) => String(m.id)).join(" ")
      : name === "data-search" ? "" : null),
  });
  // A placed result, as `placeServerHits` leaves it: marked, with its time.
  const placedFor = (hit) => ({
    messages: [hit],
    parentNode: null,
    getAttribute: (name) => (name === "data-ids" ? String(hit.id) : name === "data-search" ? ""
      : name === "data-server-hit" ? "card" : name === "data-hit-at" ? String(Date.parse(hit.timestamp)) : null),
  });
  const build = (group) => rowFor(group);
  const ids = () => list.children.map((row) => row.getAttribute("data-ids"));
  const m10 = message("10", 10), m20 = message("20", 20), m30 = message("30", 30);
  patchRows(list, [[m10], [m20], [m30]], build);
  // Placement put two results in: one older than every row, one between 20 and 30.
  const old = placedFor(message("5", 5)), mid = placedFor(message("25", 25));
  list.insertBefore(old, list.children[0]);
  list.insertBefore(mid, list.children[3]);
  assert.deepStrictEqual(ids(), ["5", "10", "20", "25", "30"]);
  // A message arrives; the redraw is handed the store's groups alone. The results stay, in place.
  patchRows(list, [[m10], [m20], [m30], [message("40", 40)]], build);
  assert.deepStrictEqual(ids(), ["5", "10", "20", "25", "30", "40"], "a redraw removed or misplaced the placed results");
  assert.equal(list.children[0], old, "the placed result older than every row was not kept");
  assert.equal(list.children[3], mid, "the placed result between two rows was not kept");
  // A redraw that drops rows keeps them too, still in time order.
  patchRows(list, [[m20], [m30]], build);
  assert.deepStrictEqual(ids(), ["5", "20", "25", "30"]);
  // The result at 25 loads for real: the redraw draws its own row, and the placed copy goes (`#1864`).
  const m25 = message("25", 25);
  patchRows(list, [[m20], [m25], [m30]], build);
  assert.deepStrictEqual(ids(), ["5", "20", "25", "30"], "a result was drawn beside its own row");
  assert.equal(list.children[2].messages[0], m25, "the row at 25 is not the real row");
  assert.equal(mid.parentNode, null, "the placed copy stayed after its own row was drawn");
  assert.equal(list.children[0], old);
});

test("`#1229 keyed-row-patching`: a redraw keeps the node of every row whose messages are the very objects it was drawn from", () => {
  const { patchRows } = CHANNEL_VIEW;
  const list = {
    children: [],
    insertBefore(row, ref) {
      const at = this.children.indexOf(row);
      if (at >= 0) this.children.splice(at, 1);
      const to = ref ? this.children.indexOf(ref) : this.children.length;
      this.children.splice(to < 0 ? this.children.length : to, 0, row);
      row.parentNode = this;
      return row;
    },
    removeChild(row) {
      const at = this.children.indexOf(row);
      if (at >= 0) this.children.splice(at, 1);
      row.parentNode = null;
      return row;
    },
  };
  const rowFor = (messages) => ({
    messages,
    parentNode: null,
    getAttribute: (name) => (name === "data-ids" ? messages.map((m) => String(m.id)).join(" ") : null),
  });
  const build = (group) => rowFor(group);
  const a = { id: "1" }, b = { id: "2" }, c = { id: "3" }, d = { id: "4" };
  patchRows(list, [[a], [b], [c]], build);
  const [rowA, rowB, rowC] = list.children;
  // The same objects, regrouped and joined by a new one: only the new group is built.
  patchRows(list, [[a, b], [c], [d]], build);
  assert.equal(list.children.length, 3);
  assert.equal(list.children[1], rowC, "an unchanged row was rebuilt instead of kept");
  assert.notEqual(list.children[0], rowA, "a regrouped row kept a node drawn for another grouping");
  assert.equal(list.children[0].messages[0], a);
  // A new object for the same id is a changed row: rebuilt, and the gone one removed.
  const c2 = { id: "3", edited: true };
  patchRows(list, [[a, b], [c2]], build);
  assert.equal(list.children.length, 2, "a row that left the list stayed in it");
  assert.notEqual(list.children[1], rowC, "a changed row kept its old node");
  assert.equal(list.children[1].messages[0], c2);
  // `kept` rows stand above the patched part, untouched.
  const head = list.children[0];
  patchRows(list, [[c2]], build, [head]);
  assert.deepStrictEqual(list.children, [head, list.children[1]]);
  assert.equal(list.children[0], head, "a kept row above the patch was moved or rebuilt");
  // A row built for one view is built again for another: what a build puts on a row is the
  // view's (a thread's tag in Main, not in the thread's own list).
  const { noteRowBuilt } = CHANNEL_VIEW;
  const forMain = list.children[1];
  noteRowBuilt(forMain, "main"); // as its build in Main noted it (`addThreadDecoration`)
  patchRows(list, [[c2]], build, [head], (drawn, incoming) => drawn === incoming, "thread");
  assert.equal(list.children[0], head, "a kept row above the patch was moved or rebuilt");
  assert.equal(list.children.length, 2);
  const forThread = list.children[1];
  assert.notEqual(forThread, forMain, "a row built for Main was kept for the thread's list");
  noteRowBuilt(forThread, "thread"); // as a build in that view notes it (`addThreadDecoration`)
  patchRows(list, [[c2]], build, [head], (drawn, incoming) => drawn === incoming, "thread");
  assert.equal(list.children[1], forThread, "a row built for the view it is drawn in was rebuilt");
});

test("`#1251 scroll-single-owner` + `#1215 collapse-anchor-below`: a collapse holds its row, the next row, its head, or the foot", () => {
  const { createScrollKeeping } = CHANNEL_VIEW;
  const tops = new Map();
  const mk = (id) => ({
    id, parentNode: null, nextElementSibling: null, getAttribute: () => null,
    getBoundingClientRect: () => ({ top: tops.get(id)[0], bottom: tops.get(id)[1] }),
  });
  const a = mk("a");
  const b = mk("b");
  const c = mk("c");
  a.nextElementSibling = b;
  b.nextElementSibling = c;
  const list = { id: "discord-log", children: [a, b, c] };
  for (const one of [a, b, c]) one.parentNode = list;
  const area = { scrollTop: 300, scrollHeight: 900, clientHeight: 200, getBoundingClientRect: () => ({ top: 0 }) };
  const els = { "discord-log": list, "pinned-log": { id: "pinned-log", children: [] }, "scroll-area": area, "load-older": { hidden: true, getBoundingClientRect: () => ({ top: 0 }) }, transcript: { children: [] } };
  let bottom = false;
  const keep = createScrollKeeping({
    el: (id) => els[id], onMain: () => true, currentView: () => "discord", channelView: () => "main", pinnedOnly: () => false,
    heldFilterRow: () => null, searchWalk: () => null, atBottom: () => bottom,
    scrollToNewest: () => {}, renderJumpNewest: () => {}, setJumpNewest: () => {},
  });
  // Head on screen: the row itself is held, so a shift above it is corrected in full.
  tops.set("a", [-40, 40]);
  tops.set("b", [40, 120]);
  tops.set("c", [120, 200]);
  keep.preservingCollapse(area, b, 0, 200, () => tops.set("b", [10, 50]));
  assert.equal(area.scrollTop, 270, "a collapse with its head on screen did not hold the row");
  // Head above the viewport, foot on screen: the next row is held (`#1215`); holding the
  // collapsed row itself, whose top never moves, would leave the next row thrown up by 60px.
  area.scrollTop = 300;
  tops.set("b", [-80, 40]);
  tops.set("c", [40, 120]);
  keep.preservingCollapse(area, b, 0, 200, () => { tops.set("b", [-80, -20]); tops.set("c", [-20, 60]); });
  assert.equal(area.scrollTop, 240, "a collapse with its head off screen did not hold the next row");
  // Taller than the room (neither its top nor the next row on screen): centered (`#1215`(c)).
  area.scrollTop = 300;
  tops.set("b", [-80, 500]);
  keep.preservingCollapse(area, b, 0, 200, () => tops.set("b", [-80, 60]));
  assert.equal(area.scrollTop, 190, "a row taller than the screen was not centered in the room");
  // At the foot (`#2076 vibe-talk-top-anchor-policy`): the touched row is held by
  // its top like anywhere else — following the foot is the arrival path's, never a
  // fold's — and the act's hold stands for the keeper pass that follows.
  area.scrollTop = 300;
  bottom = true;
  tops.set("b", [40, 120]);
  keep.preservingCollapse(area, b, 0, 200, () => {});
  assert.equal(area.scrollTop, 300, "a fold at the foot took the list to its foot instead of holding the row");
  assert.equal(keep.userChangeActive(), true, "a fold opened no user-caused hold");
});

test("`#2091 vibe-talk-shrink-anchor-policy`: the anchor invariant is one numeric function", () => {
  const { shrinkCase, anchorInvariantHolds, anchorDeltaPx, ANCHOR_TOLERANCE_PX } = CHANNEL_VIEW;
  assert.equal(ANCHOR_TOLERANCE_PX, 0.5, "the tolerance is not owner 308's half pixel");
  assert.equal(shrinkCase({ top: 40, bottom: 120 }, 0, 200), "above", "a top on screen is not the above case");
  assert.equal(shrinkCase({ top: -80, bottom: 40 }, 0, 200), "below", "a top off-screen with its bottom on screen is not the below case");
  assert.equal(shrinkCase({ top: -80, bottom: 500 }, 0, 200), "seam", "a row spanning both edges is not the seam case");
  assert.equal(anchorInvariantHolds({ kind: "above", beforeY: 100, afterY: 100.5 }), true, "a half-pixel move broke the invariant");
  assert.equal(anchorInvariantHolds({ kind: "below", beforeY: 100, afterY: 101 }), false, "a one-pixel move held the invariant");
  assert.equal(anchorInvariantHolds({ kind: "seam", beforeY: 0, afterY: 0, seamY: 100.4, centreY: 100 }), true, "a seam 0.4px off centre broke the invariant");
  assert.equal(anchorInvariantHolds({ kind: "seam", beforeY: 0, afterY: 0, seamY: 101, centreY: 100 }), false, "a seam 1px off centre held the invariant");
  assert.equal(anchorInvariantHolds({ kind: "grow", beforeY: 100, afterY: 100.2 }), true, "a grown row's held top broke the invariant");
  assert.equal(anchorInvariantHolds({ kind: "arrival-bottom", beforeY: 0, afterY: 900 }), true,
    "an arrival followed at the bottom is not the documented exception");
  assert.equal(anchorDeltaPx({ kind: "seam", beforeY: 0, afterY: 0, seamY: 97, centreY: 100 }), 3, "the seam delta is not its distance from centre");
});

test("`#2091 vibe-talk-shrink-anchor-policy`: a shrink holds above, below, or the seam at centre", () => {
  const { createScrollKeeping } = CHANNEL_VIEW;
  const tops = new Map();
  const mk = (id) => ({
    id, parentNode: null, nextElementSibling: null,
    getAttribute: (name) => (name === "data-id" ? id : null),
    getBoundingClientRect: () => ({ top: tops.get(id)[0], bottom: tops.get(id)[1] }),
  });
  const a = mk("a");
  const b = mk("b");
  const c = mk("c");
  a.nextElementSibling = b;
  b.nextElementSibling = c;
  const list = { id: "discord-log", children: [a, b, c] };
  for (const one of [a, b, c]) one.parentNode = list;
  const area = { scrollTop: 300, scrollHeight: 900, clientHeight: 200, getBoundingClientRect: () => ({ top: 0 }) };
  const els = { "discord-log": list, "pinned-log": { id: "pinned-log", children: [] }, "scroll-area": area, "load-older": { hidden: true, getBoundingClientRect: () => ({ top: 0 }) }, transcript: { children: [] } };
  const keep = createScrollKeeping({
    el: (id) => els[id], onMain: () => true, currentView: () => "discord", channelView: () => "main", pinnedOnly: () => false,
    heldFilterRow: () => null, searchWalk: () => null, atBottom: () => false,
    scrollToNewest: () => {}, renderJumpNewest: () => {}, setJumpNewest: () => {},
  });
  // Case 1, top on screen: the standing row's top is held across the shrink.
  tops.set("a", [-40, 40]);
  tops.set("b", [40, 120]);
  tops.set("c", [120, 200]);
  keep.preservingShrink(area, b, 0, 200, () => { tops.set("b", [10, 50]); tops.set("c", [50, 130]); });
  assert.equal(area.scrollTop, 270, "a shrink with its top on screen did not hold the content above");
  assert.equal(keep.userChangeActive(), true, "a shrink opened no user-caused hold");
  // Case 2, top off-screen above, bottom on screen: the next drawn row is held.
  area.scrollTop = 300;
  tops.set("b", [-80, 40]);
  tops.set("c", [40, 120]);
  keep.preservingShrink(area, b, 0, 200, () => { tops.set("b", [-80, -20]); tops.set("c", [-20, 60]); });
  assert.equal(area.scrollTop, 240, "a shrink with its top off screen did not hold the content below");
  // Case 3, spanning both edges: the seam (the shrunken row's centre) lands at the centre.
  area.scrollTop = 300;
  tops.set("b", [-80, 500]);
  keep.preservingShrink(area, b, 0, 200, () => tops.set("b", [-80, 60]));
  assert.equal(area.scrollTop, 190, "a spanning shrink did not land its seam at the centre");
});

test("`#2076 vibe-talk-top-anchor-policy`: a user-caused change at the foot holds the anchor's top; an arrival during it is chipped, not followed", () => {
  const { createScrollKeeping } = CHANNEL_VIEW;
  const handlers = {};
  const area = { scrollTop: 300, scrollHeight: 900, clientHeight: 200,
    getBoundingClientRect: () => ({ top: 0 }),
    addEventListener: (type, fn) => { handlers[type] = fn; } };
  const row = (id, top) => ({ id, parentNode: {}, getAttribute: () => null,
    getBoundingClientRect: () => ({ top, bottom: top + 40 }) });
  const rows = [row("a", -80), row("b", -40), row("c", 0), row("d", 40)];
  const log = { id: "discord-log", children: rows };
  for (const one of rows) one.parentNode = log;
  const chip = { hidden: true, getBoundingClientRect: () => ({ top: 0 }) };
  const els = { "discord-log": log, "pinned-log": { id: "pinned-log", children: [] }, "scroll-area": area, "load-older": chip, transcript: { children: [] } };
  const calls = [];
  const keep = createScrollKeeping({
    el: (id) => els[id], onMain: () => true, currentView: () => "discord", channelView: () => "main", pinnedOnly: () => false,
    heldFilterRow: () => null, searchWalk: () => null, atBottom: () => true,
    scrollToNewest: () => calls.push("newest"), renderJumpNewest: () => calls.push("jump"),
    setJumpNewest: (on, view, turns) => calls.push(["chip", view, turns]),
  });
  const before = keep.captureScroll();
  assert.equal(before.pinned, true, "the reader at the foot was not marked pinned");
  assert.equal(before.userCaused, false, "no act yet: the mark reads as an arrival's");
  keep.beginUserChange();
  const acted = keep.captureScroll();
  assert.equal(acted.userCaused, true, "a press in the list did not mark the change user-caused");
  keep.restoreScroll(acted);
  assert.equal(calls.includes("newest"), false, "a user-caused change followed the foot");
  keep.followIfPinned(true, 1, "discord");
  assert.deepStrictEqual(calls.at(-1), ["chip", "discord", 1], "an arrival during the act was followed instead of chipped");
});

test("`#2285 vibe-talk-labels-browser-tapped-message-jumps`: a tapped row keeps its top where the list cannot scroll that far, by room above or a floor below, and neither moves a row when it goes", () => {
  const { createScrollKeeping } = CHANNEL_VIEW;
  // A scroller laid out as the browser lays it: the list's top padding (the room above) adds to
  // the pane's content, the pane stands at least its min-height (the floor) tall, scrollHeight
  // never reads less than the scroller's own height, and every scroll place is clamped to
  // [0, scrollHeight - clientHeight] — on a write and whenever the content changes (`layout`).
  const handlers = {};
  const px = (value) => parseFloat(value) || 0;
  let content = 300;
  let top = 0;
  const area = {
    clientHeight: 500,
    get scrollHeight() { return Math.max(20 + pane.getBoundingClientRect().height, this.clientHeight); },
    get scrollTop() { return top; },
    set scrollTop(value) { top = Math.min(Math.max(value, 0), this.scrollHeight - this.clientHeight); },
    getBoundingClientRect: () => ({ top: 0 }),
    addEventListener: (type, fn) => { handlers[type] = fn; },
    contains: (node) => node === list || node === pane,
  };
  const layout = () => { area.scrollTop = top; };
  const pane = { parentElement: area, style: { minHeight: "" },
    getBoundingClientRect: () => ({ height: Math.max(content + px(list.style.paddingTop), px(pane.style.minHeight)) }) };
  const list = { id: "discord-log", parentElement: pane, parentNode: pane, style: { paddingTop: "", paddingBottom: "" }, children: [] };
  // The tapped row stands 100px into the list's content.
  const row = { parentNode: list, parentElement: list, getAttribute: () => null,
    getBoundingClientRect: () => ({ top: 100 + px(list.style.paddingTop) - top, bottom: 140 + px(list.style.paddingTop) - top }) };
  list.children = [row];
  const els = { "discord-log": list, "pinned-log": { id: "pinned-log", children: [] }, "scroll-area": area, "load-older": { hidden: true, getBoundingClientRect: () => ({ top: 0 }) }, transcript: { children: [] } };
  const keep = createScrollKeeping({
    el: (id) => els[id], onMain: () => true, currentView: () => "discord", channelView: () => "main", pinnedOnly: () => false,
    heldFilterRow: () => null, searchWalk: () => null, atBottom: () => false,
    scrollToNewest: () => {}, renderJumpNewest: () => {}, setJumpNewest: () => {},
  });
  // Desk: the tap left two rows that fit; the row stood at 143px, lower than the list's head
  // lets it stand (100px at scroll 0). The browser's clamp would keep it at 100 (the 43px jump).
  keep.holdRowAt(area, row, 100 - 143);
  assert.equal(row.getBoundingClientRect().top, 143, "the row did not keep its top above a list that fits");
  assert.equal(keep.headRoom(area), 43, "the room above the rows is not the 43px the clamp lacked");
  assert.equal(list.style.paddingTop, "43px", "the room is not padding on the list element itself");
  assert.equal(top, 0);
  // The next placement takes the rooms away first and answers the room above.
  assert.equal(keep.clearTapRooms(), 43);
  assert.equal(list.style.paddingTop, "", "the list's own padding was not put back");
  assert.equal(keep.headRoom(area), 0);
  // Phone: the row stood at 0px and the fitting list puts it at 100px; the floor under the pane
  // must let the scroller reach 100 even though scrollHeight hides how short the content is.
  keep.holdRowAt(area, row, 100);
  assert.equal(row.getBoundingClientRect().top, 0, "the row did not keep its top over a list that fits");
  assert.equal(top, 100);
  assert.equal(area.scrollHeight - area.clientHeight, 100, "the floor is not exactly what the place needs");
  assert.equal(list.style.paddingBottom, "", "the floor went between the rows and what follows them");
  // Content under the row shrinks afterwards (the composer gives back the chips' room): it
  // shrinks into the floor, and the browser has no foot to clamp the row to.
  content = 260;
  layout();
  assert.equal(row.getBoundingClientRect().top, 0, "content shrinking below the row moved it by the clamp");
  // The reader scrolls up 40px: only the room below the viewport's foot goes, so the place holds.
  top = 60;
  handlers.scroll();
  assert.equal(area.scrollHeight - area.clientHeight, 60, "the floor kept room the place shown does not need");
  assert.equal(top, 60, "lowering the floor moved the place");
  assert.equal(row.getBoundingClientRect().top, 40);
  // Back at the head the content stands taller than any floor left: it goes.
  top = 0;
  handlers.scroll();
  assert.equal(pane.style.minHeight, "", "the pane's own min-height was not put back");
  // Reclaim: a long list (it scrolls), a row held 60px lower than scroll 0 allows.
  content = 2000;
  top = 0;
  keep.holdRowAt(area, row, -60);
  assert.equal(keep.headRoom(area), 60);
  assert.equal(row.getBoundingClientRect().top, 160);
  // The reader scrolls 40px: part of the room still shows, so it stays.
  top = 40;
  handlers.scroll();
  assert.equal(keep.headRoom(area), 60, "room still on screen was taken away under the reader");
  assert.equal(row.getBoundingClientRect().top, 120);
  // On past it: the room goes and the place moves up by it in the same task, the row unmoved.
  top = 90;
  const seen = row.getBoundingClientRect().top;
  handlers.scroll();
  assert.equal(keep.headRoom(area), 0, "room scrolled wholly off the top was not reclaimed");
  assert.equal(list.style.paddingTop, "");
  assert.equal(top, 30);
  assert.equal(row.getBoundingClientRect().top, seen, "reclaiming the room moved the row");
});

test("`#3400 document-bookmarks`: head room accounts for the room it drops, the margin its padding releases, and where it really stands, and each pane keeps rooms of its own", () => {
  const { createScrollKeeping } = CHANNEL_VIEW;
  const px = (value) => parseFloat(value) || 0;
  // Containment by the parent chain, as the DOM has it: a fake whose scroller
  // claims to contain everything can't tell one pane or column from another.
  const within = (root, node) => {
    for (let at = node; at; at = at.parentElement || at.parentNode) if (at === root) return true;
    return false;
  };
  // A scroller with boxes: unlike the `#2285` fake above, rects follow the padding and
  // the scroll, a list can stand well below the head, and a hidden list draws nothing.
  // The fake with one list at the top is what hid all three faults here.
  const rig = () => {
    const handlers = {};
    const state = { top: 0, height: null };
    const area = {
      clientHeight: 500,
      get scrollHeight() { return state.height ? state.height() : 3000; },
      get scrollTop() { return state.top; },
      set scrollTop(value) { state.top = Math.min(Math.max(value, 0), Math.max(0, area.scrollHeight - 500)); },
      getBoundingClientRect: () => ({ top: 0, bottom: 500, height: 500 }),
      addEventListener: (type, fn) => { handlers[type] = fn; },
      contains: (node) => within(area, node),
    };
    const els = { "discord-log": { id: "discord-log", children: [] }, "pinned-log": { id: "pinned-log", children: [] }, "scroll-area": area,
      "load-older": { hidden: true, getBoundingClientRect: () => ({ top: 0, bottom: 0 }) }, transcript: { children: [] } };
    const keep = createScrollKeeping({
      el: (id) => els[id], onMain: () => true, currentView: () => "discord", channelView: () => "main", pinnedOnly: () => false,
      heldFilterRow: () => null, searchWalk: () => null, atBottom: () => false,
      scrollToNewest: () => {}, renderJumpNewest: () => {}, setJumpNewest: () => {},
    });
    return { handlers, state, area, keep };
  };

  // A document: a heading on the body, an item in a list below it, and a channel
  // list sharing the scroller. Clearing a line shifts everything below it up.
  {
    const { handlers, state, area, keep } = rig();
    let headingLine = 48, itemLine = 0, hidden = false;
    // The document and the channel stand in panes of their own, the scroller's
    // own children, and only the shown pane draws a box.
    const docPane = { style: { minHeight: "" }, children: [], parentElement: area, parentNode: area,
      contains: (node) => within(docPane, node),
      getBoundingClientRect: () => hidden ? { top: 0, bottom: 0, height: 0 }
        : { top: -state.top, bottom: 2000 - state.top, height: 2000 } };
    const chanPane = { style: { minHeight: "" }, children: [], parentElement: area, parentNode: area,
      contains: (node) => within(chanPane, node),
      getBoundingClientRect: () => !hidden ? { top: 0, bottom: 0, height: 0 }
        : { top: -state.top, bottom: 900 - state.top, height: 900 } };
    const body = { style: { paddingTop: "", paddingBottom: "" }, children: [],
      parentElement: docPane, parentNode: docPane, contains: (node) => within(body, node),
      getBoundingClientRect: () => hidden ? { top: 0, bottom: 0, height: 0 }
        : { top: 50 - state.top, bottom: 2000 - state.top, height: 1950 } };
    const ul = { style: { paddingTop: "", paddingBottom: "" }, children: [],
      parentElement: body, parentNode: body, contains: (node) => within(ul, node),
      getBoundingClientRect: () => hidden ? { top: 0, bottom: 0, height: 0 }
        : ({ top: 180 + px(body.style.paddingTop) + headingLine - state.top,
        bottom: 900 - state.top, height: 720 }) };
    const chan = { style: { paddingTop: "", paddingBottom: "" }, children: [],
      parentElement: chanPane, parentNode: chanPane, contains: (node) => within(chan, node),
      getBoundingClientRect: () => !hidden ? { top: 0, bottom: 0, height: 0 }
        : { top: -state.top, bottom: 900 - state.top, height: 900 } };
    const heading = { parentNode: body, parentElement: body, getAttribute: () => null,
      getBoundingClientRect: () => { const t = 100 + px(body.style.paddingTop) + headingLine - state.top; return { top: t, bottom: t + 30 }; } };
    const item = { parentNode: ul, parentElement: ul, getAttribute: () => null,
      getBoundingClientRect: () => { const t = 200 + px(body.style.paddingTop) + headingLine + px(ul.style.paddingTop) + itemLine - state.top; return { top: t, bottom: t + 20 }; } };
    let chanShift = 0;
    const chanRow = { parentNode: chan, parentElement: chan, getAttribute: () => null,
      getBoundingClientRect: () => { const t = 300 + px(chan.style.paddingTop) + chanShift - state.top; return { top: t, bottom: t + 40 }; } };

    // A clear at the head pads the body; the next clear, in the list below, has to
    // give back the room it drops as well as its own line, or the item jumps by 48.
    headingLine = 0;
    keep.holdRowAt(area, heading, -48);
    assert.equal(heading.getBoundingClientRect().top, 148);
    assert.equal(keep.headRoom(area), 48);
    itemLine = 36;
    const stood = item.getBoundingClientRect().top;
    itemLine = 0;
    keep.holdRowAt(area, item, -36);
    assert.equal(item.getBoundingClientRect().top, stood,
      "the second head room jumped the item by the room it dropped");
    assert.equal(body.style.paddingTop, "", "the old room still stands on the body");
    assert.equal(keep.headRoom(area), 84, "the new room is not the line plus the dropped room");
    assert.equal(state.top, 0);

    // Scrolling past the room's height isn't scrolling past the room: it stands
    // inside a list below the heading, and reclaiming it here would jump the
    // heading down by its height while holding the item.
    state.top = 100;
    handlers.scroll();
    assert.equal(keep.headRoom(area), 84, "room still on screen was reclaimed by its height alone");
    assert.equal(state.top, 100);
    // Wholly off the top, it goes, and nothing below it moves.
    state.top = 400;
    const seen = item.getBoundingClientRect().top;
    handlers.scroll();
    assert.equal(keep.headRoom(area), 0, "room scrolled wholly off the top was not reclaimed");
    assert.equal(state.top, 316);
    assert.equal(item.getBoundingClientRect().top, seen, "reclaiming the room moved the item");

    // A hidden document's room doesn't spend another view's scroll.
    state.top = 0; keep.holdRowAt(area, heading, -48);
    assert.equal(keep.headRoom(area), 48);
    hidden = true;
    state.top = 200;
    handlers.scroll();
    assert.equal(state.top, 200, "a hidden room subtracted itself from another view's scroll");
    assert.equal(keep.headRoom(area), 48);
    hidden = false;

    // Opening a document takes its predecessor's room, and only that room.
    keep.clearRoomsIn(body);
    assert.equal(keep.headRoom(area), 0, "the predecessor's room still stands over the document");
    hidden = true; state.top = 0; chanShift = -30;
    keep.holdRowAt(area, chanRow, -30);
    keep.clearRoomsIn(body);
    assert.equal(keep.headRoom(area), 30, "the reader spent a channel list's room");
  }

  // The thread lists: a first card's 36px gap seam collapses with the list's own
  // 12px, so padding releases 12px more than itself. The owner measures the row
  // rather than trusting the padding, and records the displacement it made.
  for (const [need, pad, room, scroll] of [[36, "24px", 36, 0], [2, "2px", 14, 12]]) {
    const { handlers, state, area, keep } = rig();
    let shift = 0, hidden = false;
    // The small correction stands in a list that fits the screen, as a search's
    // substitute card can: the scroller's height follows the list and its floor,
    // so the excess scroll has nowhere to go until a floor makes room for it. The
    // floor stands on the pane, not the list, as it does on the page.
    const pane = { style: { minHeight: "" }, children: [], parentNode: area, parentElement: area,
      contains: (node) => within(pane, node),
      getBoundingClientRect: () => hidden ? { top: 0, bottom: 0, height: 0 }
        : { top: -state.top, bottom: Math.max(420, px(pane.style.minHeight)) - state.top,
            height: Math.max(420, px(pane.style.minHeight)) } };
    const list = { style: { paddingTop: "", paddingBottom: "" }, children: [],
      contains: (node) => within(list, node), parentNode: pane, parentElement: pane,
      getBoundingClientRect: () => hidden ? { top: 0, bottom: 0, height: 0 }
        : { top: 20 - state.top, bottom: 420 - state.top, height: 400 } };
    if (need === 2) state.height = () => Math.max(500, 420, px(pane.style.minHeight));
    const row = { parentNode: list, parentElement: list, getAttribute: () => null,
      getBoundingClientRect: () => { const p = px(list.style.paddingTop);
        const t = 100 + p + (p > 0 ? 12 : 0) + shift - state.top; return { top: t, bottom: t + 40 }; } };
    shift = -need;
    keep.holdRowAt(area, row, -need);
    assert.equal(row.getBoundingClientRect().top, 100,
      `a ${need}px room didn't hold a card whose margin the padding releases`);
    assert.equal(list.style.paddingTop, pad);
    assert.equal(keep.headRoom(area), room, "the room recorded isn't the displacement it made");
    assert.equal(state.top, scroll);
    if (need === 2) {
      assert.ok(px(pane.style.minHeight) > 420, "no floor made the excess scroll reachable");
      // Hidden, the floor isn't another view's to trim or clear: its scroll and
      // a deliberate write to its foot both used to lose the parked place.
      const floor = pane.style.minHeight;
      hidden = true;
      state.height = () => 3000;
      state.top = 200;
      handlers.scroll();
      keep.toFoot(area);
      keep.clearTapRooms();
      assert.equal(pane.style.minHeight, floor, "a hidden floor was trimmed or cleared away");
      assert.equal(keep.holdsRoom(area), false, "a hidden floor counted in the shown view's foot");
      assert.equal(keep.headRoom(area), room, "a hidden head room was cleared away");
    }
  }

  // Two panes in the one scroller, each needing a room of the kind the other
  // already holds. Guarding the clears wasn't enough while the keeper held one
  // floor, one head room and one foot room for the page: a filter change
  // sparing the hidden document could spend its place in the same breath, by
  // needing a room for the row it placed. The shown pane's geometry decides
  // the scrollHeight, as a `display: none` pane contributes nothing to it.
  const shared = () => {
    const base = rig();
    const { state, area } = base;
    const view = { shown: "docs", heights: { docs: 600, chan: 3000 }, panes: {} };
    const content = (name) => view.heights[name]
      + px(view.panes[name].list.style.paddingTop) + px(view.panes[name].list.style.paddingBottom);
    const heightOf = (name) => Math.max(content(name), px(view.panes[name].pane.style.minHeight));
    const make = (name) => {
      const one = { shift: 0 };
      const drawn = () => view.shown === name;
      one.pane = { style: { minHeight: "" }, children: [], parentElement: area, parentNode: area,
        contains: (node) => within(one.pane, node),
        getBoundingClientRect: () => drawn() ? { top: -state.top, bottom: heightOf(name) - state.top, height: heightOf(name) }
          : { top: 0, bottom: 0, height: 0 } };
      one.list = { style: { paddingTop: "", paddingBottom: "" }, children: [],
        parentElement: one.pane, parentNode: one.pane, contains: (node) => within(one.list, node),
        getBoundingClientRect: () => drawn() ? { top: 50 - state.top, bottom: content(name) - state.top, height: content(name) - 50 }
          : { top: 0, bottom: 0, height: 0 } };
      one.row = { parentNode: one.list, parentElement: one.list, getAttribute: () => null, nextElementSibling: null,
        getBoundingClientRect: () => { if (!drawn()) return { top: 0, bottom: 0, height: 0 };
          const t = 100 + px(one.list.style.paddingTop) + one.shift - state.top; return { top: t, bottom: t + 40, height: 40 }; } };
      one.list.children = [one.row];
      view.panes[name] = one;
      return one;
    };
    const docs = make("docs"), chan = make("chan");
    state.height = () => Math.max(500, heightOf(view.shown));
    return { ...base, view, docs, chan };
  };

  // A floor each. The hidden one doesn't count at the shown view's foot while
  // it waits, the shown hold doesn't evict it, and trimming takes only the
  // floor that's drawn.
  {
    const { handlers, state, area, keep, view, docs, chan } = shared();
    state.top = 100; docs.shift = 50;
    keep.holdRowAt(area, docs.row, 50);
    assert.equal(state.top, 150);
    assert.equal(docs.pane.style.minHeight, "650px");
    view.shown = "chan"; view.heights.chan = 400; state.top = 0;
    assert.equal(keep.holdsRoom(area), false, "a hidden floor vetoed the channel's foot keepers");
    assert.equal(keep.footRoom(area), 0);
    chan.shift = 50;
    keep.holdRowAt(area, chan.row, 50);
    assert.equal(chan.row.getBoundingClientRect().top, 100, "the channel's row didn't keep its top");
    assert.equal(chan.pane.style.minHeight, "550px");
    assert.equal(docs.pane.style.minHeight, "650px", "a channel floor evicted the hidden document's");
    assert.equal(keep.holdsRoom(area), true, "the shown floor doesn't count at its own foot");
    state.top = 0;
    handlers.scroll();
    assert.equal(chan.pane.style.minHeight, "", "the drawn floor wasn't trimmed at the head");
    assert.equal(docs.pane.style.minHeight, "650px", "trimming reached the hidden floor");
    view.shown = "docs"; state.top = 150;
    assert.equal(docs.row.getBoundingClientRect().top, 0, "the document didn't come back to its parked place");
    assert.equal(keep.holdsRoom(area), true);
  }

  // Head room each, reclaimed, cleared on open and cleared for a placement
  // one pane at a time. `headRoom` is the record, drawn or not, so it sums
  // what the scroller's panes hold.
  {
    const { handlers, state, area, keep, view, docs, chan } = shared();
    docs.shift = -48;
    keep.holdRowAt(area, docs.row, -48);
    view.shown = "chan"; state.top = 0; chan.shift = -30;
    keep.holdRowAt(area, chan.row, -30);
    assert.equal(chan.list.style.paddingTop, "30px");
    assert.equal(docs.list.style.paddingTop, "48px", "channel head room evicted the hidden document's");
    assert.equal(keep.headRoom(area), 78);
    state.top = 100;
    handlers.scroll();
    assert.equal(state.top, 70, "reclaim didn't move the place up by the drawn room alone");
    assert.equal(chan.list.style.paddingTop, "", "the drawn room wasn't reclaimed off the top");
    assert.equal(docs.list.style.paddingTop, "48px", "reclaim reached the hidden room");
    state.top = 0;
    keep.holdRowAt(area, chan.row, -30);
    keep.clearRoomsIn(docs.list);
    assert.equal(docs.list.style.paddingTop, "", "opening a document left its predecessor's room");
    assert.equal(chan.list.style.paddingTop, "30px", "opening a document spent the channel's room");
    view.shown = "docs"; state.top = 0;
    keep.holdRowAt(area, docs.row, -48);
    view.shown = "chan"; state.top = 0;
    assert.equal(keep.clearTapRooms(area), 30, "a placement's clear answered another pane's room too");
    assert.equal(chan.list.style.paddingTop, "");
    assert.equal(docs.list.style.paddingTop, "48px", "a placement's clear took the hidden room");
    keep.toFoot(area);
    assert.equal(docs.list.style.paddingTop, "48px", "a write to the channel's foot took the hidden room");
  }

  // Foot room each. A hidden one carries a number, so it's the case where
  // containment did real harm: the shown view read that much nearer its foot
  // than it was. The reader's own scroll takes back only what's drawn.
  {
    const { handlers, state, area, keep, view, docs, chan } = shared();
    view.shown = "chan"; view.heights.docs = 3000;
    keep.captureScroll();
    state.top = 2500;
    keep.preservingScrollAt(area, chan.row, chan.row.getBoundingClientRect().top - 50, () => {});
    assert.equal(chan.list.style.paddingBottom, "51px");
    assert.equal(keep.footRoom(area), 51);
    view.shown = "docs"; state.top = 300;
    assert.equal(keep.footRoom(area), 0, "hidden foot room shortened the shown view's foot");
    assert.equal(keep.holdsRoom(area), false, "hidden foot room vetoed the shown view's keepers");
    state.top = 2500;
    keep.preservingScrollAt(area, docs.row, docs.row.getBoundingClientRect().top - 40, () => {});
    assert.equal(docs.list.style.paddingBottom, "41px");
    assert.equal(chan.list.style.paddingBottom, "51px", "a document hold evicted the hidden channel's foot room");
    assert.equal(keep.footRoom(area), 41, "the foot counted another pane's room in its number");
    handlers.wheel();
    state.top = 2400;
    handlers.scroll();
    assert.equal(docs.list.style.paddingBottom, "", "the reader's scroll left the drawn foot room");
    assert.equal(chan.list.style.paddingBottom, "51px", "the reader's scroll took the hidden foot room");
    view.shown = "chan";
    assert.equal(keep.footRoom(area), 51);
  }

  // The other column is another scroller, drawn at the same time: its room
  // neither evicts this one's nor answers for it, and a clear that names an
  // area leaves it alone. One that names none is a filter change placing
  // every column, so it takes what's drawn in each.
  {
    const { state, area, keep, docs } = shared();
    let sideTop = 0;
    const side = { clientHeight: 500, scrollHeight: 3000,
      get scrollTop() { return sideTop; },
      set scrollTop(value) { sideTop = Math.min(Math.max(value, 0), 2500); },
      getBoundingClientRect: () => ({ top: 0, bottom: 500, height: 500 }),
      addEventListener: () => {}, contains: (node) => within(side, node) };
    const pane = { style: { minHeight: "" }, children: [], parentElement: side, parentNode: side,
      contains: (node) => within(pane, node),
      getBoundingClientRect: () => ({ top: -sideTop, bottom: 3000 - sideTop, height: 3000 }) };
    const list = { style: { paddingTop: "", paddingBottom: "" }, children: [],
      parentElement: pane, parentNode: pane, contains: (node) => within(list, node),
      getBoundingClientRect: () => ({ top: 50 - sideTop, bottom: 3000 - sideTop, height: 2950 }) };
    const row = { parentNode: list, parentElement: list, getAttribute: () => null,
      getBoundingClientRect: () => { const t = 100 + px(list.style.paddingTop) - sideTop; return { top: t, bottom: t + 40 }; } };
    docs.shift = -48;
    keep.holdRowAt(area, docs.row, -48);
    keep.holdRowAt(side, row, -30);
    assert.equal(keep.headRoom(area), 48, "the other column's room answered for this one");
    assert.equal(keep.headRoom(side), 30);
    assert.equal(docs.list.style.paddingTop, "48px", "the other column evicted this column's room");
    assert.equal(state.top, 0);
    assert.equal(keep.clearTapRooms(area), 48);
    assert.equal(list.style.paddingTop, "30px", "a clear naming one area took the other column's room");
    assert.equal(keep.clearTapRooms(), 30);
    assert.equal(list.style.paddingTop, "");
  }

  // A host with no layout to ask keeps the old behaviour, deliberately rather
  // than by accident: a row with no parent chain to its scroller names no
  // pane, so that scroller holds one shared set, and a box that can't be read
  // counts as drawn, so a deliberate clear there takes what it would have.
  {
    const { area, keep } = rig();
    area.contains = () => true;
    const lists = [0, 1].map(() => ({ style: { paddingTop: "", paddingBottom: "" }, children: [] }));
    const rows = lists.map((list) => ({ parentNode: list, getAttribute: () => null }));
    keep.holdRowAt(area, rows[0], -48);
    assert.equal(keep.headRoom(area), 48);
    keep.holdRowAt(area, rows[1], -30);
    assert.equal(lists[0].style.paddingTop, "", "the shared set kept two head rooms");
    assert.equal(lists[1].style.paddingTop, "30px");
    lists[1].getBoundingClientRect = () => { throw new Error("no layout"); };
    assert.equal(keep.clearTapRooms(area), 30, "an unreadable box didn't count as drawn");
  }
});

test("`#1251 scroll-single-owner`: a redraw that replaces the anchor row is held by the row re-found by id", () => {
  const { createScrollKeeping } = CHANNEL_VIEW;
  let shift = 0;
  const row = (id, top) => ({
    id, parentNode: null, getAttribute: (name) => (name === "data-id" ? id : null),
    getBoundingClientRect: () => ({ top: top + shift, bottom: top + shift + 40 }),
  });
  const oldRows = [row("a", -80), row("b", -40), row("c", 0), row("d", 40)];
  const list = { id: "discord-log", children: oldRows };
  for (const one of oldRows) one.parentNode = list;
  const area = { scrollTop: 300, getBoundingClientRect: () => ({ top: 0 }) };
  const els = { "discord-log": list, "pinned-log": { id: "pinned-log", children: [] }, "scroll-area": area, "load-older": { hidden: true, getBoundingClientRect: () => ({ top: 0 }) }, transcript: { children: [] } };
  const keep = createScrollKeeping({
    el: (id) => els[id], onMain: () => true, currentView: () => "discord", channelView: () => "main", pinnedOnly: () => false,
    heldFilterRow: () => null, searchWalk: () => null, atBottom: () => false,
    scrollToNewest: () => {}, renderJumpNewest: () => {}, setJumpNewest: () => {},
  });
  // The redraw replaces every row (the held node detached) and the content above the anchor
  // grows by 25px in the replacement: the reader is corrected by the re-found row, not left
  // where the shorter interim list clamped the scroll.
  keep.preservingScroll(() => {
    shift = 25;
    const fresh = [row("a", -80), row("b", -40), row("c", 0), row("d", 40)];
    for (const one of oldRows) one.parentNode = null;
    for (const one of fresh) one.parentNode = list;
    list.children = fresh;
  });
  assert.equal(area.scrollTop, 325, "a replaced anchor row was not re-found by id and held");
});

test("`#1057 newest-count-chip`: the rows below the reading position, from the last row wholly on screen", () => {
  const { rowsBelowReadingPosition } = CHANNEL_VIEW;
  const row = (top, bottom) => ({ getBoundingClientRect: () => ({ top, bottom }) });
  // Head at 0, foot at 100: the first row is scrolled off, the next two stand wholly on screen,
  // the fourth is cut at the foot and the fifth is below it.
  const rows = [row(-40, 0), row(0, 40), row(40, 80), row(80, 120), row(120, 160)];
  assert.equal(rowsBelowReadingPosition(rows, 0, 100), 2, "the cut row and the one under it stand below");
  assert.equal(rowsBelowReadingPosition(rows.slice(0, 3), 0, 100), 0, "the last row on screen wholly is the foot");
  assert.equal(rowsBelowReadingPosition([], 0, 100), 0);
  // Within a pixel of either edge still stands wholly on screen, as the keys read it.
  assert.equal(rowsBelowReadingPosition([row(-1, 101), row(101, 141)], 0, 100), 1);
  // Nothing wholly on screen — one row taller than the room: the reader is on it, and what
  // follows it is below.
  assert.equal(rowsBelowReadingPosition([row(-50, 150), row(150, 190), row(190, 230)], 0, 100), 2);
  // Wholly below the room keeps every row below.
  assert.equal(rowsBelowReadingPosition([row(200, 240), row(240, 280)], 0, 100), 2);
});

test("`#624 voice-page-modularity`: the card at the top of a thread moves up from its card, and each part ends with its own animation", () => {
  const { createCardFlight } = CHANNEL_VIEW;
  const node = (top) => {
    const attrs = new Map();
    const style = new Map();
    return {
      style: { setProperty: (name, value) => style.set(name, value), getPropertyValue: (name) => style.get(name) || "" },
      setAttribute: (name, value) => attrs.set(name, value), removeAttribute: (name) => attrs.delete(name),
      hasAttribute: (name) => attrs.has(name), getBoundingClientRect: () => ({ left: 10, top }),
    };
  };
  const timers = [];
  let ms = 300;
  let links = 0;
  let scheduled = 0;
  const flight = createCardFlight({
    clock: { setTimeout: (run, wait) => { timers.push({ run, wait }); return timers.length; }, clearTimeout: (h) => { timers[h - 1] = null; } },
    ms: () => ms, drawn: () => true, linksShown: () => false, drawLinks: () => { links += 1; }, scheduleLinks: () => { scheduled += 1; },
    frame: () => true,
  });
  const card = node(0);
  const pane = node(100);
  flight.flyThreadCard(card, { left: 10, top: 240 }, pane);
  assert.equal(card.hasAttribute("data-flying"), true);
  assert.equal(card.style.getPropertyValue("--flight-y"), "240px", "it starts where its card was");
  assert.equal(pane.hasAttribute("data-arriving"), true);
  assert.equal(timers[0].wait, 400, "the timer outlasts the stylesheet's length");
  flight.endCardFlightPart(card, { target: {} });
  assert.equal(card.hasAttribute("data-flying"), true, "an animation of something in the card is not its own");
  flight.endCardFlightPart(card, { target: card });
  assert.equal(card.hasAttribute("data-flying"), false);
  assert.equal(scheduled, 1);
  flight.endCardFlightPart(pane, { target: pane });
  assert.equal(timers[0], null, "the second part ending ends the flight");
  ms = 0;
  flight.flyThreadCard(card, { left: 10, top: 240 }, pane);
  assert.equal(card.hasAttribute("data-flying"), false, "less motion: nothing moves");
  ms = 300;
  flight.flyThreadCard(card, null, pane);
  assert.equal(card.hasAttribute("data-flying"), false, "no card on screen to come from");
  flight.flyThreadCard(card, { left: 10, top: 240 }, pane);
  flight.endCardFlight();
  assert.equal(card.hasAttribute("data-flying") || pane.hasAttribute("data-arriving"), false, "ended wherever it had got to");
  assert.equal(links, 0, "no line followed with the lines not drawn");
});

test("`#624 voice-page-modularity`: the backlog control asks twice, and disarms by itself after its window", () => {
  const { createArming } = CHANNEL_VIEW;
  const timers = [];
  let drawn = 0;
  const arming = createArming({
    clock: { setTimeout: (run, ms) => { timers.push({ run, ms }); return timers.length; }, clearTimeout: (h) => { timers[h - 1] = null; } },
    ms: () => 4000, drawn: () => { drawn += 1; },
  });
  assert.equal(arming.armed(), false);
  arming.arm();
  assert.equal(arming.armed(), true);
  assert.equal(timers[0].ms, 4000);
  arming.arm();
  assert.equal(timers[0], null, "arming again starts the window afresh");
  timers[1].run();
  assert.equal(arming.armed(), false, "the window passed");
  arming.arm();
  arming.disarm();
  assert.equal(arming.armed(), false);
  assert.equal(timers[2], null);
  assert.equal(drawn, 5);
});

test("`#624 voice-page-modularity`: the code works on the left column except inside inColumn, which always puts it back", () => {
  const { createColumnWork } = CHANNEL_VIEW;
  const columns = { main: { name: "main", left: false }, side: { name: "side", left: false } };
  const work = createColumnWork(columns);
  assert.equal(work.active(), columns.main);
  assert.equal(work.side(), false);
  const seen = work.inColumn(columns.side, () => [work.active().name, work.side()]);
  assert.deepStrictEqual(seen, ["side", true]);
  assert.equal(work.active(), columns.main, "the left column is worked on again");
  assert.equal(columns.side.left, true, "the right column was worked on and left");
  assert.equal(columns.main.left, false);
  assert.throws(() => work.inColumn(columns.side, () => { throw new Error("drawn wrong"); }), /drawn wrong/);
  assert.equal(work.side(), false, "a throw still puts the left column back");
  assert.equal(work.inColumn(columns.main, () => "same"), "same", "the column already worked on runs as it is");
});

test("`#624 voice-page-modularity`: the ColumnWork port's reader sees the working column as it switches, and switching stays the port's", () => {
  const { createColumnWork } = CHANNEL_VIEW;
  const columns = { main: { name: "main", left: false }, side: { name: "side", left: false } };
  const port = createColumnWork(columns);
  const reader = port;
  assert.deepStrictEqual([reader.active().name, reader.side()], ["main", false]);
  port.inColumn(columns.side, () => {
    assert.deepStrictEqual([reader.active().name, reader.side()], ["side", true], "the reader did not follow the switch");
  });
  assert.deepStrictEqual([reader.active().name, reader.side()], ["main", false]);
  assert.deepStrictEqual(Object.keys(reader).sort(), ["active", "inColumn", "side", "useColumn"],
    "the port grew a second way to the working column");
});

test("`#624 voice-page-modularity`: the layout on screen, and each place held for the way back, taken once", () => {
  const { createLayoutShown } = CHANNEL_VIEW;
  const shown = createLayoutShown();
  assert.deepStrictEqual([shown.layout(), shown.sideUp(), shown.fit()], ["one", false, false]);
  shown.setThreadList(true);
  assert.deepStrictEqual([shown.layout(), shown.sideUp(), shown.threadList()], ["list", true, true]);
  shown.setThreadList(false);
  shown.setColumns(true);
  assert.deepStrictEqual([shown.layout(), shown.sideUp(), shown.columns()], ["two", true, true]);
  assert.equal(shown.noteFit(true), true, "the window now draws two columns");
  assert.equal(shown.noteFit(true), false, "and saying so again changes nothing");
  assert.equal(shown.fit(), true);
  shown.askOneColumn({ view: "flat" });
  assert.deepStrictEqual(shown.takeOneColumn(), { view: "flat" });
  assert.equal(shown.takeOneColumn(), null, "the view asked for is shown once");
  for (const [hold, take] of [["holdListPlace", "takeListPlace"], ["holdListCards", "takeListCards"], ["holdLeftColumn", "takeLeftColumn"]]) {
    assert.equal(shown[take](), null, `${take}: nothing held yet`);
    shown[hold]({ channel: "c1" });
    assert.deepStrictEqual(shown[take](), { channel: "c1" }, `${take}: what was held`);
    assert.equal(shown[take](), null, `${take}: spent by the change that took it`);
  }
  const seen = [];
  shown.whileRestoring(() => seen.push(shown.restoring()));
  assert.throws(() => shown.whileRestoring(() => { throw new Error("drawn wrong"); }), /drawn wrong/);
  assert.deepStrictEqual([seen, shown.restoring()], [[true], false], "restoring only while putting a view back, throw or not");
});

test("`#624 voice-page-modularity`: the cards keep what they drew only under the same whole, and never once forgotten", () => {
  const { createCardsDrawn } = CHANNEL_VIEW;
  const drawn = createCardsDrawn();
  assert.equal(drawn.changed(""), false, "nothing drawn reads as drawn from nothing");
  assert.equal(drawn.changed("s1"), true);
  assert.equal(drawn.redraw("s1", "w1"), false, "the first pass keeps nothing");
  drawn.keep({ whole: "w1", threads: new Map([["t1", "card"]]), main: new Map() });
  assert.equal(drawn.changed("s1"), false, "the same signature draws nothing");
  assert.equal(drawn.redraw("s2", "w1"), true, "under the same whole, what was drawn is kept");
  assert.equal(drawn.kept().threads.get("t1"), "card");
  assert.equal(drawn.redraw("s3", "w2"), false, "under another whole it is not");
  drawn.setCount(4, 1);
  drawn.forget();
  assert.equal(drawn.changed("s3"), true, "forgotten: the next pass draws whatever it is");
  assert.equal(drawn.redraw("s3", "w1"), false, "and keeps nothing");
  // Retention, not only reuse (`#3469` fold): retrying the whole the cards
  // were drawn under can't bring an element back, because the forget took
  // what the last pass drew rather than only the signature over it.
  assert.deepStrictEqual([drawn.kept().whole, drawn.kept().threads.size, drawn.kept().main.size],
    ["", 0, 0], "every thread's card stayed in memory for nobody");
  assert.deepStrictEqual(drawn.count(), { cards: 0, shown: 0 });
  drawn.setCount(5, 2);
  assert.deepStrictEqual(drawn.count(), { cards: 5, shown: 2 });
  const seen = [];
  drawn.whileOpening(() => seen.push(drawn.opening()));
  assert.throws(() => drawn.whileOpening(() => { throw new Error("drawn wrong"); }), /drawn wrong/);
  assert.deepStrictEqual([seen, drawn.opening()], [[true], false]);
});

test("`#624 voice-page-modularity`: a block is read as it nears the screen, through one observer, and at once where nothing can watch", () => {
  const { createUnpackWatch, UNPACK_NEAR_PX } = CHANNEL_VIEW;
  const read = [];
  const root = { name: "side-scroll" };
  const row = (id) => ({ getAttribute: (name) => (name === "data-unpack-thread" ? id : null) });
  assert.equal(typeof globalThis.IntersectionObserver, "undefined", "the premise: node has no observer");
  createUnpackWatch({ root: () => root, read: (id) => read.push(id) }).watch(row("t0"), "t0");
  assert.deepStrictEqual(read, ["t0"], "nothing can watch: read at once");
  const made = [];
  globalThis.IntersectionObserver = class {
    constructor(callback, options) {
      this.callback = callback;
      this.options = options;
      this.watched = new Set();
      made.push(this);
    }
    observe(target) { this.watched.add(target); }
    unobserve(target) { this.watched.delete(target); }
    disconnect() { this.watched.clear(); this.gone = true; }
  };
  try {
    const watch = createUnpackWatch({ root: () => root, read: (id) => read.push(id) });
    const [a, b, c] = [row("t1"), row("t2"), row("t3")];
    watch.watch(a, "t1");
    watch.watch(b, "t2");
    assert.equal(made.length, 1, "one observer for every block");
    assert.deepStrictEqual(made[0].options, { root, rootMargin: `${UNPACK_NEAR_PX}px` });
    made[0].callback([{ isIntersecting: false, target: a }, { isIntersecting: true, target: b }]);
    assert.deepStrictEqual(read, ["t0", "t2"], "only the block near the screen is read");
    assert.deepStrictEqual([...made[0].watched], [a], "and watched no more");
    watch.unwatch(a);
    assert.equal(made[0].watched.size, 0);
    watch.stop();
    assert.equal(made[0].gone, true);
    watch.watch(c, "t3");
    assert.equal(made.length, 2, "stopped, the next block makes a new observer");
  } finally {
    delete globalThis.IntersectionObserver;
  }
});

test("`#624 voice-page-modularity`: the cards note when read runs stand suspended, and dress unpacked rows later only inside the pass", () => {
  const { createCardsDrawn } = CHANNEL_VIEW;
  const drawn = createCardsDrawn();
  assert.equal(drawn.noteSuspended(false), false, "drawn unsuspended, and still so");
  assert.equal(drawn.noteSuspended(true), true, "a filter now chooses rows");
  assert.equal(drawn.noteSuspended(true), false, "and it was noted");
  assert.equal(drawn.dressedAfter(), false);
  const seen = [];
  drawn.whileDressedAfter(true, () => seen.push(drawn.dressedAfter()));
  drawn.whileDressedAfter(false, () => seen.push(drawn.dressedAfter()));
  assert.throws(() => drawn.whileDressedAfter(true, () => { throw new Error("drawn wrong"); }), /drawn wrong/);
  assert.deepStrictEqual([seen, drawn.dressedAfter()], [[true, false], false]);
});

test("`#624 voice-page-modularity`: what stands under the lists, as each keeper noted it, and the send card's moves told to Main's", () => {
  const { createUnderLists } = CHANNEL_VIEW;
  const card = { hidden: false, getAttribute: () => "dock", offsetHeight: 30 };
  const under = createUnderLists({
    el: () => ({ offsetHeight: 50 }),
    leftEl: (id) => (id === "post-confirm" ? card : { clientHeight: 500 }),
    screens: () => ({ screen: () => "main" }),
  });
  under.cardMoved(40);
  under.cardCame(12);
  assert.deepStrictEqual([under.main(), under.side()], [null, null], "nothing before the first report");
  under.noteMain({ list: 600, dock: 50 });
  under.cardMoved(246);
  assert.deepStrictEqual(under.main(), { list: 600, dock: 296 }, "a move of the card is no growth");
  under.cardCame(12);
  assert.deepStrictEqual(under.main(), { list: 600, dock: 296, gap: 12 });
  under.noteSide({ list: 500, dock: 50 });
  assert.deepStrictEqual(under.side(), { list: 500, dock: 50 }, "the right column's note is its own");
  under.cardMovedUnderLists(-246);
  assert.deepStrictEqual(under.main(), { list: 600, dock: 50, gap: 12 }, "the card's move back is no growth either");
  under.cardCameUnderLists(7);
  assert.deepStrictEqual(under.main(), { list: 600, dock: 50, gap: 7 }, "the card's coming was not told by its wrapper");
  assert.equal(under.heightUnderLists(), 80, "the dock and the docked card are not both measured");
  under.cardsPlacedUnderLists();
  assert.deepStrictEqual(under.side(), { list: 500, dock: 80 }, "the cards placed were not noted as they stand");
});

test("`#624 voice-page-modularity`: which rows are being built is said only while they are, and their builder's answer comes back", () => {
  const { createRowDrawing } = CHANNEL_VIEW;
  const drawing = createRowDrawing();
  assert.deepStrictEqual([drawing.pinned(), drawing.main()], [false, false]);
  assert.deepStrictEqual(drawing.whilePinned(() => [drawing.pinned(), drawing.main()]), [true, false]);
  assert.deepStrictEqual(drawing.whileMain(() => [drawing.pinned(), drawing.main()]), [false, true]);
  assert.throws(() => drawing.whileMain(() => { throw new Error("drawn wrong"); }), /drawn wrong/);
  assert.deepStrictEqual([drawing.pinned(), drawing.main()], [false, false], "a throw still stops it");
});

test("`#624 voice-page-modularity`: a filter change nested in another is one change, and each walk back knows whether it is still the one under way", () => {
  const { createFilterChanges } = CHANNEL_VIEW;
  const changes = createFilterChanges();
  assert.equal(changes.changing(), false);
  const seen = changes.whileChanging(() => [changes.changing(), changes.whileChanging(() => changes.changing())]);
  assert.deepStrictEqual([seen, changes.changing()], [[true, true], false]);
  assert.throws(() => changes.whileChanging(() => { throw new Error("placed wrong"); }), /placed wrong/);
  assert.equal(changes.changing(), false, "a throw still ends the change");
  assert.equal(changes.endWalk(), false, "no walk to end");
  const first = changes.startWalk("c1");
  assert.deepStrictEqual([first.context, changes.walking(), changes.isWalk(first)], ["c1", true, true]);
  const second = changes.startWalk("c1");
  assert.deepStrictEqual([changes.isWalk(first), changes.isWalk(second)], [false, true], "overtaken by another");
  assert.equal(changes.endWalk(), true);
  assert.deepStrictEqual([changes.walking(), changes.isWalk(second)], [false, false]);
});

test("`#624 voice-page-modularity`: one row menu open at a time, and only the open one's close forgets it", () => {
  const { createRowMenus } = CHANNEL_VIEW;
  const menus = createRowMenus();
  const closedBy = [];
  const menu = (name) => {
    const close = () => { closedBy.push(name); menus.closed(close); };
    return { root: { name }, close, button: { name } };
  };
  const [a, b] = [menu("a"), menu("b")];
  assert.equal(menus.open(), null);
  menus.opened(a);
  assert.equal(menus.open(), a);
  menus.opened(a);
  assert.deepStrictEqual(closedBy, [], "opening the open one again closes nothing");
  menus.opened(b);
  assert.deepStrictEqual([closedBy, menus.open()], [["a"], b], "opening another closes the one open");
  menus.closed(a.close);
  assert.equal(menus.open(), b, "a menu already closed forgets nothing");
  b.close();
  assert.equal(menus.open(), null);
});

test("`#624 voice-page-modularity`: the open reply's record starts with no reply open, from its column, and each record is its own", () => {
  const { createReplyState } = CHANNEL_VIEW;
  const main = { name: "main" };
  const state = createReplyState(main);
  assert.deepStrictEqual(state, {
    target: null, channelId: null,
    routing: { viewThread: null, thread: null, branch: null, into: null, unknown: false, removed: false, note: "" },
    column: main, docked: false, pending: null, focusTaken: false, quote: null, list: null, gathered: false, anchor: null,
  });
  // The page writes it as the reply opens and moves; a second record shares nothing with the first.
  state.routing.note = "a new thread";
  state.docked = true;
  const other = createReplyState(main);
  assert.deepStrictEqual([other.routing.note, other.docked], ["", false], "two records share their routing or their state");
});

test("`#624 voice-page-modularity`: the pane the keys moved last starts as the first, and is the one they moved since", () => {
  const { createLastPane } = CHANNEL_VIEW;
  const [main, side] = [{ name: "main" }, { name: "side" }];
  const last = createLastPane(main);
  assert.equal(last.current(), main);
  last.take(side);
  assert.equal(last.current(), side);
  last.take(main);
  assert.equal(last.current(), main);
});

test("`#624 voice-page-modularity`: one summary timer for the soonest moment any source's cards are owed, armed again only when it moves", () => {
  const { createSummaryWatch } = CHANNEL_VIEW;
  const timers = [];
  let fired = 0;
  const watch = createSummaryWatch({
    setTimer: (run, ms) => { const timer = { run, ms, cleared: false }; timers.push(timer); return timer; },
    clearTimer: (timer) => { timer.cleared = true; },
    fired: () => { fired += 1; },
  });
  watch.owe("cards", 5000, 1000);
  assert.deepStrictEqual([timers.length, timers[0].ms, watch.at()], [1, 4000, 5000]);
  watch.owe("thread-card", 9000, 1000);
  assert.equal(timers.length, 1, "a later moment armed another timer");
  watch.owe("thread-card", 3000, 1000);
  assert.deepStrictEqual([timers.length, timers[0].cleared, timers[1].ms], [2, true, 2000], "a sooner moment did not move the timer");
  timers[1].run();
  assert.deepStrictEqual([fired, watch.at()], [1, Infinity]);
  // Fired, every source is forgotten: the next one told arms the timer alone.
  watch.owe("cards", Infinity, 2000);
  assert.equal(timers.length, 2, "nothing owed armed a timer");
});

test("`#624 voice-page-modularity`: the search's and the filter chips' listeners toggle each filter, type a filter change in place, and Enter and Escape act on the field", async () => {
  const { mountFilterChips } = CHANNEL_VIEW;
  const { LINK_KINDS } = await moduleForTests("src/present/rows/index.ts");
  const log = [];
  const elements = new Map();
  const el = (id) => {
    if (!elements.has(id)) {
      const listeners = [];
      elements.set(id, { id, value: "", listeners,
        addEventListener: (type, listener) => listeners.push({ type, listener }),
        removeEventListener: (type, listener) => {
          const at = listeners.findIndex((one) => one.type === type && one.listener === listener);
          if (at >= 0) listeners.splice(at, 1);
        } });
    }
    return elements.get(id);
  };
  const fire = (id, type, event = {}) => { for (const one of el(id).listeners.filter((each) => each.type === type)) one.listener(event); };
  const state = { open: false, pinned: false, links: false, hidden: new Set(["pr"]), raw: false, query: "", typed: true, side: false, older: false };
  const chips = mountFilterChips({
    intoView: (element, block, inline) => { if (typeof element.scrollIntoView === "function") element.scrollIntoView(inline === undefined ? { block } : { block, inline }); },
    byId: el,
    searchOpen: () => state.open,
    setSearchOpen: (open) => log.push(`search ${open}`),
    pinnedOnly: () => state.pinned,
    setPinnedOnly: (...args) => log.push(`pinned ${args.join(" ")}`),
    linksOnly: () => state.links,
    setLinksOnly: (on) => log.push(`links ${on}`),
    cycleAuthorFilter: (...args) => log.push(`author ${args.length}`),
    linkKindHidden: (kind) => state.hidden.has(kind),
    setLinkKindShown: (kind, shown) => log.push(`kind ${kind} ${shown}`),
    linksRaw: () => state.raw,
    setLinksRaw: (raw) => log.push(`raw ${raw}`),
    setLinksUrlsOnly: (on) => log.push(`urls ${on}`),
    setLinksIncludeText: (on) => log.push(`link text ${on}`),
    keepingFilterPlace: (change) => { log.push("keep place ("); change(); log.push(")"); },
    liftingHideRead: (change) => { log.push("lift ("); change(); log.push(")"); },
    // The search keeps its own form of the words, so what is asked of it afterwards is its query, not the field's text.
    setQuery: (text) => { state.query = `<${text}>`; log.push(`query ${text}`); },
    query: () => state.query,
    setMarked: (text) => log.push(`marked ${JSON.stringify(text)}`),
    searchTyped: (text) => { log.push(`typed? ${JSON.stringify(text)}`); return state.typed; },
    renderEveryColumnsTools: () => log.push("chips"),
    // `#1913`: typing runs the fast pass in the event and defers the full change; the double
    // runs the deferred change at once so its order stands in the log.
    applySearchFast: () => log.push("fast"),
    deferFullSearch: (fn) => { log.push("defer"); fn(); },
    sideColumnUp: () => state.side,
    refilterSideCards: () => log.push("side cards"),
    markSearchSoon: () => log.push("mark soon"),
    markSearchNow: () => log.push("mark now"),
    rememberSearch: (term) => log.push(`remember ${JSON.stringify(term)}`),
    historyOlder: (current) => { log.push(`older? ${JSON.stringify(current)}`); return state.recall ?? null; },
    historyNewer: () => { log.push("newer?"); return state.recall ?? null; },
    historyReset: () => log.push("history reset"),
    searchOlderFromField: () => { log.push("older"); return state.older; },
    noteSearchScreen: () => log.push("note screen"),
    landSearchEntry: () => log.push("land"),
    settleFocus: () => log.push("settle"),
    swallow: (event) => log.push(`swallow ${event.key}`),
  });
  const run = (act) => { log.length = 0; act(); return [...log]; };
  assert.deepStrictEqual([run(() => fire("search-toggle", "click")), run(() => fire("links-filter", "click")),
    run(() => fire("author-filter", "click", { type: "click" })), run(() => { el("links-urls-only").checked = true; fire("links-urls-only", "change"); }),
    run(() => fire("search-close", "click"))],
  [["search true"], ["links true"], ["author 0"], ["urls true"], ["search false", "settle"]],
  "a chip did not toggle, the X did not close through the same path, or the pin chip passed more than its one argument");
  assert.deepStrictEqual(LINK_KINDS.map(({ chip }) => run(() => fire(chip, "click"))[0]), LINK_KINDS.map(({ kind }) => `kind ${kind} ${kind === "pr"}`));
  let into = null;
  fire("link-kinds", "focusin", { target: { scrollIntoView: (options) => { into = options; } } });
  fire("link-kinds", "focusin", { target: null });
  assert.deepStrictEqual(into, { block: "nearest", inline: "nearest" });
  // `#1913`: the fast/deferred typing split stands only over a long list; give the double one.
  el("discord-log").children = { length: 500 };
  el("search-field").value = "foo";
  // `#1984`: over a long list the settled pass is coalesced — the typed words become the marked
  // words inside the deferred change, and no separate mark timer follows the keystroke.
  assert.deepStrictEqual(run(() => fire("search-field", "input")), ["history reset", "note screen", "query foo", "typed? \"<foo>\"", "fast", "defer", "marked \"<foo>\"", "keep place (", "lift (", "chips", ")", ")", "land"]);
  state.typed = false;
  state.side = true;
  el("search-field").value = " ";
  // `#2423`: cleared, even over a long list, the change runs at once (no fast pass ahead of the
  // place-keeper), so the message found among the results is measured before the rows come back.
  assert.deepStrictEqual(run(() => fire("search-field", "input")), ["history reset", "note screen", "query  ", "typed? \"< >\"", "marked \"< >\"", "keep place (", "lift (", "chips", "side cards", ")", ")", "land", "mark soon"],
    "a cleared search kept its marks, ran the fast pass ahead of the place-keeper, or the right column's cards were not filtered again");
  assert.deepStrictEqual([run(() => fire("search-field", "keydown", { key: "Enter" })), run(() => { state.older = true; fire("search-field", "keydown", { key: "Enter" }); }),
    run(() => fire("search-field", "keydown", { key: "Escape" })), run(() => fire("search-field", "keydown", { key: "Escape", isComposing: true })),
    run(() => fire("search-field", "keydown", { key: "Enter", isComposing: true })), run(() => fire("search-field", "keydown", { key: "a" }))],
  [["mark now", "remember \" \"", "older"], ["mark now", "remember \" \"", "older", "swallow Enter"], ["history reset", "search false", "settle", "swallow Escape"], [], [], []]);
  // `#1816 vibe-talk-search-history-up-arrow`: Up with nothing to recall is left alone; a
  // recalled term lands in the field and filters as if typed, and the key is swallowed.
  state.typed = true;
  state.side = false;
  state.recall = null;
  assert.deepStrictEqual(run(() => fire("search-field", "keydown", { key: "ArrowUp" })), ["older? \" \""]);
  assert.deepStrictEqual(run(() => fire("search-field", "keydown", { key: "ArrowDown" })), ["newer?"]);
  state.recall = "held";
  assert.deepStrictEqual(run(() => fire("search-field", "keydown", { key: "ArrowUp" })),
    ["older? \" \"", "note screen", "query held", "typed? \"<held>\"", "keep place (", "lift (", "chips", ")", ")", "land", "mark soon", "swallow ArrowUp"],
    "a recalled term, one deliberate key, did not apply at once");
  // `#3217`: an ordinary resident list (150 rows on a phone) defers the full change
  // too, with no fast pass ahead of it and its marks after it, as the immediate
  // pass always ordered them.
  el("discord-log").children = { length: 150 };
  el("search-field").value = "foo";
  assert.deepStrictEqual(run(() => fire("search-field", "input")),
    ["history reset", "note screen", "query foo", "typed? \"<foo>\"", "defer", "keep place (", "lift (", "chips", ")", ")", "land", "mark soon"]);
  assert.deepStrictEqual(run(() => fire("search-field", "keydown", { key: "ArrowDown", isComposing: true })), [],
    "a history key was answered while an input method composed");
  chips.unmount();
  assert.deepStrictEqual([...elements.values()].filter((one) => one.listeners.length > 0).map((one) => one.id), [], "a listener was left mounted");
});

test("`#624 voice-page-modularity`: watching the lists answers a scroll at once, decides once per burst of resizes after the task, leaves the right column's own rooms unwatched, and stops", () => {
  const { mountListWatch } = CHANNEL_VIEW;
  const log = [];
  const element = (id, children = []) => {
    const listeners = [];
    return { id, children, listeners,
      addEventListener: (type, listener) => listeners.push({ type, listener }),
      removeEventListener: (type, listener) => {
        const at = listeners.findIndex((one) => one.type === type && one.listener === listener);
        if (at >= 0) listeners.splice(at, 1);
      } };
  };
  const area = element("scroll-area", [element("pane-discord"), element("pane-voice")]);
  const overscroll = element("side-overscroll");
  const overextend = element("side-overextend");
  const side = element("side-scroll", [element("side-log"), overscroll, overextend, element("side-cards")]);
  // The right column's elements are found only through leftById, as the page finds them in either column.
  const ids = { "scroll-area": area };
  const leftIds = { "side-scroll": side, "side-overscroll": overscroll, "side-overextend": overextend };
  const watchers = [];
  const asked = [];
  const tasks = [];
  const state = { resize: true, back: false, returnRow: null, onScreen: false, sideShowing: false };
  const deps = {
    byId: (id) => ids[id],
    leftById: (id) => leftIds[id],
    canWatchSizes: () => { asked.push("can watch?"); return state.resize; },
    sizeWatcher: (report) => {
      asked.push("size watcher");
      const watcher = { report, watched: [], stopped: false, observe(box) { this.watched.push(box.id); }, disconnect() { this.stopped = true; } };
      watchers.push(watcher);
      return watcher;
    },
    afterThisTask: (act) => tasks.push(act),
    placeChipsOverComposer: () => log.push("chips off the box"),
    renderJumpNewest: () => log.push("jump"),
    replyBackOffered: () => state.back,
    replyReturnRow: () => state.returnRow,
    dropReplyBack: () => log.push("drop back"),
    rowOnScreen: (row) => { log.push(`on screen? ${row}`); return state.onScreen; },
    renderScrollTools: () => log.push("tools"),
    maybeLoadOlder: () => log.push("older"),
    maybeLoadOlderTurns: () => log.push("older turns"),
    requestVisibleSummaries: (...args) => log.push(`summaries ${args.length}`),
    fitGrowingBoxes: () => log.push("fit boxes"),
    scheduleColumnLinks: () => log.push("links"),
    fitOverscroll: (on) => log.push(`fit room ${on.id}`),
    sideShowing: () => state.sideShowing,
    renderSideJumpNewest: () => log.push("side jump"),
  };
  const watch = mountListWatch(deps);
  const scroll = () => { log.length = 0; for (const one of area.listeners.filter((each) => each.type === "scroll")) one.listener({}); return [...log]; };
  const runTasks = () => { log.length = 0; for (const act of tasks.splice(0)) act(); return [...log]; };
  assert.deepStrictEqual(scroll(), ["chips off the box", "jump", "older", "older turns", "summaries 0"]);
  state.back = true;
  assert.deepStrictEqual(scroll(), ["chips off the box", "jump", "drop back", "tools", "older", "older turns", "summaries 0"], "a way back to a reply that has gone was kept");
  state.returnRow = "r";
  assert.deepStrictEqual(scroll(), ["chips off the box", "jump", "on screen? r", "older", "older turns", "summaries 0"], "a way back to a reply off screen was dropped");
  state.onScreen = true;
  assert.deepStrictEqual(scroll(), ["chips off the box", "jump", "on screen? r", "drop back", "tools", "older", "older turns", "summaries 0"]);
  assert.deepStrictEqual(watchers.map((one) => one.watched), [["scroll-area", "pane-discord", "pane-voice"], ["side-scroll", "side-log", "side-cards"]],
    "a list or a part of it went unwatched, or the right column's own rooms were watched");
  const [main, right] = watchers;
  main.report();
  main.report();
  right.report();
  assert.equal(tasks.length, 2, "a burst of resizes asked for more than one decision per list");
  assert.deepStrictEqual(runTasks(), ["jump", "chips off the box", "fit boxes", "links", "fit room side-scroll", "links"], "the decisions were made inside the report, or the right column jumped while not showing");
  state.sideShowing = true;
  right.report();
  main.report();
  assert.deepStrictEqual(runTasks(), ["fit room side-scroll", "side jump", "links", "jump", "chips off the box", "fit boxes", "links"], "a later burst was not decided again");
  watch.unmount();
  assert.deepStrictEqual([area.listeners.length, watchers.map((one) => one.stopped)], [0, [true, true]], "the scroll listener or a size watcher outlived unmount");
  state.resize = false;
  watchers.length = 0;
  asked.length = 0;
  const bare = mountListWatch(deps);
  assert.deepStrictEqual([asked, area.listeners.length], [["can watch?"], 1],
    "a browser with no ResizeObserver lost the scroll listener, or a watcher was asked of it");
  bare.unmount();
  // `#2277 vibe-talk-key-scroll-freezes-11-26`: with the chips' measure and stand apart, a scroll makes
  // every read of its pass before its first write: the chips measured, the jump (which reads the foot
  // before it writes), then the chips stood; and a burst of resizes decides the same way.
  state.resize = true;
  state.back = false;
  state.sideShowing = false;
  watchers.length = 0;
  tasks.length = 0;
  const split = mountListWatch({ ...deps, measureChipsTop: () => { log.push("measure chips"); return 7; },
    standChips: (top) => log.push(`stand chips ${top}`) });
  assert.deepStrictEqual(scroll(), ["measure chips", "jump", "stand chips 7", "older", "older turns", "summaries 0"],
    "a scroll wrote before the jump read the foot");
  watchers[0].report();
  assert.deepStrictEqual(runTasks(), ["measure chips", "jump", "stand chips 7", "fit boxes", "links"],
    "a burst of resizes wrote before the jump read the foot");
  split.unmount();
});

test("`#2276` the scroll chain runs as one debug span where the page wires one, in the same order", () => {
  const { mountListWatch } = CHANNEL_VIEW;
  const log = [];
  const listeners = [];
  const area = { id: "scroll-area", children: [], addEventListener: (type, listener) => listeners.push({ type, listener }), removeEventListener: () => {} };
  const watch = mountListWatch({
    byId: () => area, leftById: () => area, canWatchSizes: () => false, sizeWatcher: () => null, afterThisTask: () => {},
    placeChipsOverComposer: () => log.push("chips"), renderJumpNewest: () => log.push("jump"),
    replyBackOffered: () => false, replyReturnRow: () => null, dropReplyBack: () => {}, rowOnScreen: () => false,
    renderScrollTools: () => {}, maybeLoadOlder: () => log.push("older"), maybeLoadOlderTurns: () => log.push("older turns"),
    requestVisibleSummaries: () => log.push("summaries"), fitGrowingBoxes: () => {}, scheduleColumnLinks: () => {},
    fitOverscroll: () => {}, sideShowing: () => false, renderSideJumpNewest: () => {},
    debugSpan: (name, fn) => { log.push(`open ${name}`); const answer = fn(); log.push(`close ${name}`); return answer; },
  });
  for (const one of listeners.filter((each) => each.type === "scroll")) one.listener({});
  assert.deepStrictEqual(log, ["open scroll-chain", "chips", "jump", "older", "older turns", "summaries", "close scroll-chain"]);
  watch.unmount();
});

test("`#624 voice-page-modularity`: the keepers hold a reader on the newest line as the dock grows, keep the right column's reader on its foot only where nothing else holds it, measure the arrows once per burst, and stop", () => {
  const { mountListKeepers, createUnderLists } = CHANNEL_VIEW;
  const log = [];
  const box = (id, extra = {}) => ({ id, clientHeight: 500, clientWidth: 400, scrollTop: 100, scrollHeight: 2000, children: [], listeners: [],
    addEventListener(type, listener, options) { this.listeners.push({ type, listener, options }); },
    removeEventListener(type, listener) { this.listeners = this.listeners.filter((one) => one.type !== type || one.listener !== listener); }, ...extra });
  const main = box("scroll-area", { children: [box("pane-discord")] });
  const sideLog = box("side-log");
  const overscroll = box("side-overscroll");
  const overextend = box("side-overextend");
  const side = box("side-scroll", { children: [sideLog, overscroll, overextend] });
  const log2 = box("discord-log");
  const els = { "scroll-area": main, "discord-log": log2 };
  const lefts = { "side-scroll": side, "side-log": sideLog, "side-overscroll": overscroll, "side-overextend": overextend };
  const watchers = [];
  const timers = [];
  const state = { sizes: true, screen: "main", view: "discord", dock: 50, bottom: new Set(), quick: false, landing: false, filter: false,
    writing: false, written: false, writingIn: false, sideUp: true, showing: true, mode: "thread", opening: false, columns: true, threadList: false, walk: false, held: null };
  const columns = { main: { name: "main", mode: "main" }, side: { name: "side", get mode() { return state.mode; } } };
  const was = globalThis.setTimeout;
  globalThis.setTimeout = (act) => { timers.push(act); return timers.length; };
  try {
    const underLists = createUnderLists({
      el: () => ({ offsetHeight: 0 }),
      leftEl: () => ({ hidden: true, getAttribute: () => null, clientHeight: 0 }),
      screens: () => ({ screen: () => "main" }),
    });
    const keepers = mountListKeepers({
      canWatchSizes: () => state.sizes,
      sizeWatcher: (report) => { const watcher = { report, watched: [], stopped: false, observe(target) { this.watched.push(target.id); }, disconnect() { this.stopped = true; } }; watchers.push(watcher); return watcher; },
      el: (id) => els[id],
      leftEl: (id) => lefts[id],
      screens: { screen: () => state.screen, view: () => state.view },
      underLists,
      cardsDrawn: { opening: () => state.opening },
      columns,
      layoutShown: { columns: () => state.columns, threadList: () => state.threadList },
      bottomSlackPx: 24,
      heightUnderLists: () => state.dock,
      quickReplyHolds: () => state.quick,
      placeQuickReply: () => log.push("quick reply placed"),
      entryLandingHolds: () => state.landing,
      entryState: () => ({ landing: { row: "landing-row", first: "landing-first" } }),
      placeEntryLanding: (row, first) => log.push(`landing ${row} ${first}`),
      keepFilterHold: () => state.filter,
      heldFilterRow: () => state.held,
      searchWalkAnchored: () => state.walk,
      voiceCall: () => ({ writingToAgent: () => state.writing, keepComposerInView: () => log.push("call box kept") }),
      keepWrittenBox: (area) => { if (state.written) log.push(`box kept ${area.id}`); return state.written; },
      writingIn: () => state.writingIn,
      atBottom: (area, slack) => { log.push(`at bottom? ${area.id} ${slack}`); return state.bottom.has(area.id); },
      followFoot: (area) => log.push(`follow ${area.id}`),
      toFoot: (area) => { area.scrollTop = area.scrollHeight; }, toPosition: (area, top) => { area.scrollTop = top; },
      sideColumnUp: () => state.sideUp,
      sideShowing: () => state.showing,
      inColumn: (column, act) => { log.push(`in ${column.name}`); return act(); },
      fitOverextend: (area) => log.push(`fit room ${area.id}`),
      holdOverscrollReader: (area) => log.push(`hold ${area.id}`),
      channelContextKey: () => "c1",
      pinsView: () => ({ only: false }),
      measureReplyArrows: () => log.push("arrows"),
    });
    // `#2617`: Main's dock watcher also watches the list itself, so a row above a jump's
    // landed target settling taller (only the list's height changes) re-places the target.
    assert.deepStrictEqual(watchers.map((one) => one.watched), [["scroll-area", "discord-log"], ["side-scroll"], ["side-log"], ["pane-discord"], ["discord-log"], ["side-log"]],
      "a list went unwatched, or the right column's own rooms were watched");
    const [mainDock, sideDock, footKeeper, mainFootKeeper, arrows, sideArrows] = watchers;
    const run = (act) => { log.length = 0; act(); return [...log]; };
    // Main's list: the first report notes; the dock growing under a reader at the foot keeps them on it.
    assert.deepStrictEqual(run(() => mainDock.report()), []);
    state.dock = 92;
    state.bottom = new Set(["scroll-area"]);
    main.scrollTop = 100;
    assert.deepStrictEqual(run(() => mainDock.report()), ["at bottom? scroll-area 66"]);
    assert.equal(main.scrollTop, 2000, "a reader on the newest line was left above it as the dock grew");
    state.dock = 130;
    state.bottom = new Set();
    main.scrollTop = 100;
    assert.deepStrictEqual(run(() => mainDock.report()), ["at bottom? scroll-area 62"]);
    assert.equal(main.scrollTop, 100, "a reader up the list was moved");
    for (const [hold, said] of [["quick", "quick reply placed"], ["landing", "landing landing-row landing-first"]]) {
      state[hold] = true;
      state.dock += 10;
      assert.deepStrictEqual(run(() => mainDock.report()), [said], `the dock keeper did not leave ${hold} to its own rule`);
      state[hold] = false;
    }
    state.filter = true;
    state.dock += 10;
    assert.deepStrictEqual(run(() => mainDock.report()), [], "a filter's hold was moved");
    state.filter = false;
    state.writing = true;
    main.clientHeight = 300;
    assert.deepStrictEqual(run(() => mainDock.report()), ["call box kept"], "the call's box was not kept in view as the list shrank");
    state.writing = false;
    state.written = true;
    assert.deepStrictEqual(run(() => mainDock.report()), ["box kept scroll-area"]);
    state.written = false;
    state.screen = "settings";
    state.dock += 40;
    assert.deepStrictEqual(run(() => mainDock.report()), [], "growth off the main screen was followed");
    state.screen = "main";
    // `#269 approval-card-inline` x `#281 view-keys`. A send card coming up docked under the thread list: the reader at
    // Main's foot is judged by how far from it they were just before, not by how near it they are left.
    main.clientHeight = 500;
    mainDock.report();
    for (const [gap, kept] of [[20, true], [80, false]]) {
      underLists.cardCame(gap);
      state.dock += 60;
      main.scrollTop = 100;
      state.bottom = new Set(["scroll-area"]);
      assert.deepStrictEqual(run(() => mainDock.report()), [], "the card's coming was judged by where the reader is left");
      assert.equal(main.scrollTop, kept ? 2000 : 100, `a reader ${gap}px from the foot as the card came was ${kept ? "not " : ""}taken to it`);
    }
    state.bottom = new Set();
    // The right column under the same dock: the cards follow their foot unless they are opening; a thread, in its column.
    assert.deepStrictEqual(run(() => sideDock.report()), ["in side"], "the right column's first report did more than note");
    state.dock += 30;
    state.mode = "list";
    state.bottom = new Set(["side-scroll"]);
    assert.deepStrictEqual(run(() => sideDock.report()), ["at bottom? side-scroll 54", "follow side-scroll"]);
    state.opening = true;
    state.dock += 30;
    assert.deepStrictEqual(run(() => sideDock.report()), [], "the cards followed their foot while opening");
    state.opening = false;
    state.mode = "thread";
    state.dock += 30;
    assert.deepStrictEqual(run(() => sideDock.report()), ["in side", "at bottom? side-scroll 54", "follow side-scroll"]);
    state.landing = true;
    state.dock += 30;
    assert.deepStrictEqual(run(() => sideDock.report()), ["in side", "landing landing-row landing-first"]);
    state.landing = false;
    state.showing = false;
    state.dock += 30;
    assert.deepStrictEqual(run(() => sideDock.report()), [], "a column not showing was kept");
    state.showing = true;
    state.screen = "help";
    state.dock += 30;
    sideDock.report();
    state.screen = "main";
    state.bottom = new Set(["side-scroll"]);
    assert.deepStrictEqual(run(() => sideDock.report()), ["in side", "at bottom? side-scroll 54", "follow side-scroll"],
      "growth while another screen was up was not reckoned from the column as the reader left it");
    // The right column's foot keeper: a reader on the newest line, the column the same size and showing the same, is kept on it.
    const scrolled = () => { for (const one of side.listeners.filter((each) => each.type === "scroll")) one.listener(); };
    assert.deepStrictEqual(side.listeners.map((one) => [one.type, one.options]), [["scroll", { passive: true }]]);
    state.bottom = new Set(["side-scroll"]);
    footKeeper.report();
    scrolled();
    state.bottom = new Set();
    assert.deepStrictEqual(run(() => footKeeper.report()), ["fit room side-scroll", "hold side-scroll", "in side", "at bottom? side-scroll 1", "in side", "follow side-scroll", "at bottom? side-scroll undefined"]);
    scrolled();
    state.bottom = new Set(["side-scroll"]);
    footKeeper.report();
    side.clientWidth = 300;
    state.bottom = new Set();
    assert.ok(!run(() => footKeeper.report()).includes("follow side-scroll"), "a resize of the column was taken for its content changing");
    state.bottom = new Set(["side-scroll"]);
    footKeeper.report();
    state.walk = true;
    state.bottom = new Set();
    assert.ok(!run(() => footKeeper.report()).includes("follow side-scroll"), "a reader the search's walk holds was taken to the foot");
    state.walk = false;
    // `#1144 scrollback-typing-jump`. Main's foot keeper: follow is one state, noted from the reader's
    // own scrolls; while writing at the foot, late growth is followed; a caret reveal never turns it on.
    const fireMain = (type) => { for (const one of main.listeners.filter((each) => each.type === type)) one.listener(); };
    main.clientWidth = 400;
    main.clientHeight = 500;
    main.scrollTop = 1500;
    state.bottom = new Set(["scroll-area"]);
    fireMain("wheel");
    fireMain("scroll");
    state.bottom = new Set();
    state.writingIn = true;
    assert.ok(run(() => mainFootKeeper.report()).includes("follow scroll-area"),
      "a writer at Main's foot was left above it as its rows grew");
    state.writingIn = false;
    assert.ok(!run(() => mainFootKeeper.report()).includes("follow scroll-area"),
      "a reader at the foot not writing was followed (that reader is offered the jump)");
    fireMain("touchstart");
    fireMain("scroll");
    state.writingIn = true;
    assert.ok(!run(() => mainFootKeeper.report()).includes("follow scroll-area"),
      "follow stayed on after the reader's own scroll up the list");
    state.bottom = new Set(["scroll-area"]);
    fireMain("input");
    fireMain("scroll");
    state.bottom = new Set();
    assert.ok(!run(() => mainFootKeeper.report()).includes("follow scroll-area"),
      "a caret reveal in the instant after typing turned follow on");
    state.writingIn = false;
    // `#1251 scroll-single-owner`: the first report after a view switch may only
    // re-note (`invalidateDock`): neither keeper makes a decision from a reading
    // taken while the other list stood in the same scroller, dock growth included.
    keepers.invalidateDock();
    assert.equal(keepers.followingMain(), false, "a pre-switch foot note still read as following");
    // A scroll of the scroller, and a report while the other list stands (these rows
    // hidden), spend nothing: the re-take is still owed when Main's list comes back.
    state.bottom = new Set(["scroll-area"]);
    fireMain("scroll");
    assert.equal(keepers.followingMain(), false, "a scroll under the other list seeded Main's follow");
    log2.hidden = true;
    assert.deepStrictEqual(run(() => mainFootKeeper.report()), []);
    assert.equal(keepers.followingMain(), false, "a report under the other list spent the re-take");
    log2.hidden = false;
    state.bottom = new Set(["scroll-area"]);
    main.scrollTop = 100;
    assert.deepStrictEqual(run(() => mainFootKeeper.report()), ["at bottom? scroll-area 12"]);
    assert.equal(main.scrollTop, 100, "the foot report after a switch followed a stale note");
    // The next report judges by the same rules again.
    state.bottom = new Set();
    state.writingIn = true;
    assert.ok(run(() => mainFootKeeper.report()).includes("follow scroll-area"),
      "the foot keeper stopped keeping after the invalidation");
    state.writingIn = false;
    // A change of layout is a change of what the list shows too: a foot note from the
    // other layout does not read as following until the keeper re-seeds it in this one.
    state.threadList = true;
    assert.equal(keepers.followingMain(), false, "a foot note from the other layout still read as following");
    state.bottom = new Set(["scroll-area"]);
    assert.deepStrictEqual(run(() => mainFootKeeper.report()), ["at bottom? scroll-area 12"]);
    assert.equal(keepers.followingMain(), true, "the re-seeded foot note did not read as following");
    state.threadList = false;
    state.bottom = new Set();
    // The arrows: one measure per burst, after the task; the right column's only while it shows, in its column.
    arrows.report();
    arrows.report();
    sideArrows.report();
    assert.equal(timers.length, 2, "a burst asked for more than one measure");
    assert.deepStrictEqual(run(() => { for (const act of timers.splice(0)) act(); }), ["arrows", "in side", "arrows"]);
    state.showing = false;
    sideArrows.report();
    assert.deepStrictEqual(run(() => { for (const act of timers.splice(0)) act(); }), [], "the right column's arrows were measured while it was not showing");
    keepers.unmount();
    assert.deepStrictEqual([side.listeners.length, watchers.every((one) => one.stopped)], [0, true], "a listener or a watcher outlived unmount");
    // Without a ResizeObserver: nothing watched, and no scroll listener for the foot keeper either.
    mountListKeepers({ canWatchSizes: () => false, sizeWatcher: () => assert.fail("a watcher was made"), el: (id) => els[id], leftEl: (id) => lefts[id] });
    assert.equal(side.listeners.length, 0, "the foot keeper listened without a watcher to keep");
  } finally {
    globalThis.setTimeout = was;
  }
});

test("`#624 voice-page-modularity`: the lists' gestures and scrolls are every one passive, reach the act each names, and come down again", () => {
  const { mountListGestures } = CHANNEL_VIEW;
  const log = [];
  const target = (id) => ({ id, listeners: [],
    addEventListener(type, listener, options) { this.listeners.push({ type, listener, options }); log.push(`listen ${id} ${type}${options && options.passive ? " passive" : ""}`); },
    removeEventListener(type, listener) { this.listeners = this.listeners.filter((one) => one.type !== type || one.listener !== listener); } });
  const main = target("scroll-area");
  const leftMain = target("left-scroll-area");
  const side = target("side-scroll");
  const doc = target("document");
  const fire = (on, type, event) => { for (const one of on.listeners.filter((each) => each.type === type)) one.listener(event); };
  const was = globalThis.document;
  globalThis.document = doc;
  try {
    const gestures = mountListGestures({
      byId: (id) => ({ "scroll-area": main })[id],
      leftById: (id) => ({ "scroll-area": leftMain, "side-scroll": side })[id],
      pullStart: (event) => log.push(`pull start ${event.id}`),
      pullMove: (event) => log.push(`pull move ${event.id}`),
      pullEnd: (...args) => { log.push(`pull end ${args.length}`); return "the refresh"; },
      pullCancel: (...args) => log.push(`pull cancel ${args.length}`),
      scheduleColumnLinks: (...args) => log.push(`links ${args.length}`),
      footWheel: (event) => log.push(`foot wheel ${event.id}`),
      footScrolled: (timeStamp) => log.push(`foot scrolled ${timeStamp}`),
      finishPackSlide: (...args) => log.push(`slide ended ${args.length}`),
    });
    assert.deepStrictEqual(log, ["listen scroll-area touchstart passive", "listen scroll-area touchmove passive", "listen scroll-area touchend passive",
      "listen scroll-area touchcancel passive", "listen left-scroll-area scroll passive", "listen side-scroll scroll passive", "listen side-scroll wheel passive",
      "listen side-scroll wheel passive", "listen side-scroll keydown passive", "listen side-scroll scroll passive", "listen document visibilitychange"],
      "a listener was added out of the page's order, or one that only reads was not passive");
    log.length = 0;
    fire(main, "touchstart", { id: "t1" });
    fire(main, "touchmove", { id: "t2" });
    const ended = main.listeners.find((one) => one.type === "touchend").listener({ id: "t3" });
    assert.equal(ended, "the refresh", "the touchend listener did not answer the refresh it started, which the page suite waits for");
    fire(main, "touchcancel", { id: "t4" });
    fire(leftMain, "scroll", {});
    fire(side, "wheel", { id: "w" });
    fire(side, "keydown", {});
    fire(side, "scroll", { timeStamp: 42 });
    fire(side, "scroll", undefined);
    fire(doc, "visibilitychange", {});
    assert.deepStrictEqual(log, ["pull start t1", "pull move t2", "pull end 0", "pull cancel 0", "links 0", "foot wheel w", "slide ended 0", "slide ended 0",
      "links 0", "foot scrolled 42", "links 0", "foot scrolled -Infinity", "links 0"],
      "a gesture reached the wrong act, or a scroll with no time was not read as the earliest");
    gestures.unmount();
    assert.deepStrictEqual([main, leftMain, side, doc].map((one) => one.listeners.length), [0, 0, 0, 0], "a listener outlived unmount");
  } finally {
    globalThis.document = was;
  }
});

test("`#624 voice-page-modularity`: the list's tools reach the act each names, in the page's order, the action menu's items close it after their own acts, and come down again", () => {
  const { mountListControls } = CHANNEL_VIEW;
  const log = [];
  const nodes = {};
  const target = (id) => (nodes[id] ||= { id, listeners: [], checked: false,
    addEventListener(type, listener, options) { this.listeners.push({ type, listener }); log.push(`listen ${id} ${type}${options && options.passive ? " passive" : ""}`); },
    removeEventListener(type, listener) { this.listeners = this.listeners.filter((one) => one.type !== type || one.listener !== listener); },
    focus(options) { log.push(`focus ${id} ${options && options.preventScroll}`); } });
  const press = (id, type = "click") => nodes[id].listeners.filter((one) => one.type === type).map((one) => one.listener({}));
  let hidden = false;
  let inside = true;
  let autoplaying = false;
  const controls = mountListControls({
    byId: (id) => target(id),
    leftById: (id) => target(`left ${id}`),
    loadOlder: () => { log.push("older"); return "older asked"; },
    searchInAll: () => { log.push("search in All"); return "in All asked"; },
    serverMore: () => { log.push("server more"); return "more asked"; },
    toggleServerHits: () => { log.push("server line"); },
    toggleBucket: (id) => { log.push(`bucket ${id}`); },
    toggleEntireThreads: () => { log.push("entire threads"); },
    searchAllChannels: (on) => log.push(`all channels ${on}`),
    searchFurther: () => { log.push("further"); return "further asked"; },
    loadOlderTurns: () => { log.push("older turns"); return "turns asked"; },
    setAllFolded: (folded) => log.push(`folded ${folded}`),
    cycleReadMode: (...args) => log.push(`read mode ${args.length}`),
    clearBacklog: () => { log.push("clear backlog"); return "cleared"; },
    undoDismissal: () => { log.push("undo"); return "undone"; },
    toggleSummaries: () => log.push("summaries"),
    readerHidden: () => hidden,
    setReaderHidden: (wanted) => { hidden = wanted; log.push(`reader hidden ${wanted}`); },
    closeSpeedPopover: () => log.push("pace closed"),
    cycleAutoplay: () => { autoplaying = !autoplaying; log.push(`autoplay ${autoplaying}`); },
    focusInActionMenu: () => inside,
    closeActionMenu: () => log.push("menu closed"),
    jumpToNewest: () => log.push("newest"),
  });
  assert.deepStrictEqual(log, ["listen load-older click", "listen left search-in-all click", "listen server-line click", "listen search-bucket-thread click", "listen search-bucket-main click", "listen search-bucket-threads click", "listen search-bucket-transcripts click", "listen search-entire-threads click", "listen server-more click",
    "listen search-all-channels change", "listen search-further click", "listen load-older-turns click", "listen collapse-all click",
    "listen expand-all click", "listen todo-filter click", "listen clear-backlog click", "listen undo-dismiss click", "listen summarise click",
    "listen reader-toggle click", "listen autoplay-toggle click", "listen expand-all click", "listen collapse-all click", "listen summarise click",
    "listen reader-toggle click", "listen autoplay-toggle click", "listen discuss-menu-open click", "listen jump-newest click"], "a listener was added out of the page's order");
  log.length = 0;
  assert.deepStrictEqual(press("load-older"), ["older asked"], "the control did not answer what it started, which the page suite waits for");
  // Each control answers what its act started, which the page suite waits for.
  assert.deepStrictEqual([press("left search-in-all"), press("server-more")], [["in All asked"], ["more asked"]]);
  press("server-line");
  press("search-bucket-main");
  nodes["search-all-channels"].checked = true;
  press("search-all-channels", "change");
  assert.deepStrictEqual([press("search-further"), press("load-older-turns")], [["further asked"], ["turns asked"]]);
  press("todo-filter");
  assert.deepStrictEqual([press("clear-backlog"), press("undo-dismiss")], [["cleared"], ["undone"]]);
  press("jump-newest");
  assert.deepStrictEqual(log, ["older", "search in All", "server more", "server line", "bucket main", "all channels true", "further", "older turns", "read mode 0",
    "clear backlog", "undo", "newest"]);
  log.length = 0;
  // The menu's items: each one's act, then the menu closed and the keys back on the hamburger where they were in it.
  press("expand-all");
  inside = false;
  press("collapse-all");
  press("summarise");
  inside = true;
  press("reader-toggle");
  press("reader-toggle");
  assert.deepStrictEqual(log, ["folded false", "menu closed", "focus action-menu-open true", "folded true", "menu closed", "summaries", "menu closed",
    "reader hidden true", "pace closed", "menu closed", "focus action-menu-open true", "reader hidden false", "menu closed", "focus action-menu-open true"],
    "an item's act came after the menu closed, Hide reader left the pace popover open, or Show reader closed it again");
  log.length = 0;
  // `#886 voice-page-autoplay`, `#3220`. Autoplay's cycle, each press closing the menu after it.
  press("autoplay-toggle");
  press("autoplay-toggle");
  assert.deepStrictEqual(log, ["autoplay true", "menu closed", "focus action-menu-open true", "autoplay false", "menu closed",
    "focus action-menu-open true"], "the menu's Autoplay did not cycle it before closing the menu");
  controls.unmount();
  assert.ok(Object.values(nodes).every((one) => one.listeners.length === 0), "a listener outlived unmount");
});

test("`#624 voice-page-modularity`: the thread's back gesture commits only a long enough swipe right in a thread, the right column's controls reach their acts in the page's order, and come down again", () => {
  const { mountSideControls, SWIPE_COMMIT_PX } = CHANNEL_VIEW;
  const log = [];
  const nodes = {};
  const target = (id) => (nodes[id] ||= { id, listeners: [],
    addEventListener(type, listener, options) { this.listeners.push({ type, listener }); log.push(`listen ${id} ${type}${options && options.passive ? " passive" : ""}`); },
    removeEventListener(type, listener) { this.listeners = this.listeners.filter((one) => one.type !== type || one.listener !== listener); } });
  const fire = (id, type, event = {}) => nodes[id].listeners.filter((one) => one.type === type).map((one) => one.listener(event));
  let inThread = true;
  let gesture = null;
  const controls = mountSideControls({
    byId: (id) => target(id),
    leftById: (id) => target(`left ${id}`),
    inThread: () => inThread,
    backGesture: () => gesture,
    setBackGesture: (start) => { gesture = start; },
    claimClick: () => log.push("click claimed"),
    closeThread: () => { log.push("thread closed"); return "closing"; },
    toggleColumns: () => log.push("columns"),
    closeSide: () => log.push("side closed"),
    threadCardIds: ["thread-card", "side-thread-card"],
    threadCardPressed: (card, event) => log.push(`card ${card.id} ${event.n}`),
    endCardFlightPart: (node, event) => log.push(`flight ${node.id} ${event.n}`),
    loadOlderThreads: () => log.push("older threads"),
    searchReplies: () => log.push("replies"),
    nextUnpack: () => log.push("unpack"),
    unpackAll: () => log.push("unpack all"),
    unpackLastK: () => log.push("unpack lastk"),
    unpackLastKField: () => log.push("unpack k"),
    toggleMainRows: () => log.push("main"),
    nextOrder: () => log.push("order"),
  });
  assert.deepStrictEqual(log, ["listen scroll-area pointerdown", "listen scroll-area pointerup", "listen scroll-area pointercancel",
    "listen column-toggle click", "listen side-close click", "listen left thread-card click", "listen left side-thread-card click",
    "listen left thread-card animationend", "listen left side-thread-card animationend", "listen left pane-discord animationend",
    "listen left side-pane animationend", "listen side-more-threads click", "listen left side-search-replies click", "listen left side-unpack click",
    "listen left side-unpack-all click", "listen left side-unpack-lastk click", "listen left side-unpack-k change",
    "listen left side-main click", "listen left side-order click"], "a listener was added out of the page's order");
  log.length = 0;
  const swipe = (down, up) => { fire("scroll-area", "pointerdown", down); fire("scroll-area", "pointerup", up); };
  const touch = (x, y, target = { tagName: "li" }) => ({ pointerType: "touch", clientX: x, clientY: y, target });
  swipe(touch(10, 10), touch(10 + SWIPE_COMMIT_PX, 20));
  assert.deepStrictEqual(log, ["click claimed", "thread closed"], "a long enough swipe right did not leave the thread");
  assert.equal(gesture, null, "the gesture outlived its pointerup");
  log.length = 0;
  swipe(touch(10, 10), touch(9 + SWIPE_COMMIT_PX, 10));
  swipe(touch(10, 10), touch(10 + SWIPE_COMMIT_PX, 20 + SWIPE_COMMIT_PX));
  swipe({ ...touch(10, 10), pointerType: "mouse" }, touch(500, 10));
  swipe(touch(10, 10, { tagName: "textarea" }), touch(500, 10));
  inThread = false;
  swipe(touch(10, 10), touch(500, 10));
  inThread = true;
  fire("scroll-area", "pointerdown", touch(10, 10));
  fire("scroll-area", "pointercancel");
  fire("scroll-area", "pointerup", touch(500, 10));
  assert.deepStrictEqual(log, [], "a short, steep, mouse, in-a-box, out-of-thread or cancelled swipe left the thread");
  fire("column-toggle", "click");
  fire("side-close", "click");
  fire("left side-thread-card", "click", { n: 1 });
  fire("left side-pane", "animationend", { n: 2 });
  fire("side-more-threads", "click");
  fire("left side-search-replies", "click");
  fire("left side-unpack", "click");
  fire("left side-main", "click");
  fire("left side-order", "click");
  assert.deepStrictEqual(log, ["columns", "side closed", "card left side-thread-card 1", "flight left side-pane 2", "older threads", "replies", "unpack", "main", "order"]);
  controls.unmount();
  assert.ok(Object.values(nodes).every((one) => one.listeners.length === 0), "a listener outlived unmount");
});

test("the right column's controls mount past a control the page does not have, wiring every other one", () => {
  const { mountSideControls } = CHANNEL_VIEW;
  const log = [];
  const nodes = {};
  const target = (id) => (nodes[id] ||= { id, listeners: [],
    addEventListener(type, listener) { this.listeners.push({ type, listener }); log.push(`listen ${id} ${type}`); },
    removeEventListener(type, listener) { this.listeners = this.listeners.filter((one) => one.type !== type || one.listener !== listener); } });
  // The lookup answers null for two controls, as `document.getElementById` does for an id the
  // markup lacks: mounting must not throw the boot away with them.
  const missing = new Set(["side-more-threads", "left side-search-replies", "left side-unpack-k"]);
  const controls = mountSideControls({
    byId: (id) => (missing.has(id) ? null : target(id)),
    leftById: (id) => (missing.has(`left ${id}`) ? null : target(`left ${id}`)),
    inThread: () => false,
    backGesture: () => null,
    setBackGesture: () => {},
    claimClick: () => {},
    closeThread: () => {},
    toggleColumns: () => log.push("columns"),
    closeSide: () => {},
    threadCardIds: ["thread-card", "side-thread-card"],
    threadCardPressed: () => {},
    endCardFlightPart: () => {},
    loadOlderThreads: () => log.push("older threads"),
    searchReplies: () => log.push("replies"),
    nextUnpack: () => log.push("unpack"),
    unpackAll: () => {},
    unpackLastK: () => {},
    unpackLastKField: () => log.push("unpack k"),
    toggleMainRows: () => {},
    nextOrder: () => log.push("order"),
  });
  assert.deepStrictEqual(log, ["listen scroll-area pointerdown", "listen scroll-area pointerup", "listen scroll-area pointercancel",
    "listen column-toggle click", "listen side-close click", "listen left thread-card click", "listen left side-thread-card click",
    "listen left thread-card animationend", "listen left side-thread-card animationend", "listen left pane-discord animationend",
    "listen left side-pane animationend", "listen left side-unpack click",
    "listen left side-unpack-all click", "listen left side-unpack-lastk click",
    "listen left side-main click", "listen left side-order click"],
    "a missing control took its neighbours' listeners with it, or was wired anyway");
  log.length = 0;
  for (const id of ["column-toggle", "left side-unpack", "left side-order"]) {
    for (const one of nodes[id].listeners.filter((l) => l.type === "click")) one.listener({});
  }
  assert.deepStrictEqual(log, ["columns", "unpack", "order"], "a wired control beside a missing one did not reach its act");
  controls.unmount();
  assert.ok(Object.values(nodes).every((one) => one.listeners.length === 0), "a listener outlived unmount");
});

test("`#890 voice-page-linked-highlight`: the linked message is marked on every drawing of its row until Esc, its × or another link puts the mark out", () => {
  const { createLinkedMark, LINKED_MARK_WORDS } = CHANNEL_VIEW;
  const element = (tag, className = "") => {
    const attrs = new Map();
    const listeners = [];
    const el = {
      tagName: tag.toUpperCase(), className, children: [], textContent: "", listeners,
      setAttribute: (name, value) => attrs.set(name, String(value)), getAttribute: (name) => attrs.get(name) ?? null,
      hasAttribute: (name) => attrs.has(name), removeAttribute: (name) => attrs.delete(name),
      append: (...kids) => el.children.push(...kids),
      insertBefore: (kid, ref) => { const at = ref ? el.children.indexOf(ref) : -1; el.children.splice(at < 0 ? el.children.length : at, 0, kid); },
      removeChild: (kid) => { el.children.splice(el.children.indexOf(kid), 1); },
      addEventListener: (type, listener) => listeners.push({ type, listener }),
    };
    return el;
  };
  const was = globalThis.document;
  globalThis.document = { createElement: (tag) => element(tag) };
  try {
    const state = { channel: "c1", shown: true, rows: [], dismissed: 0 };
    // Each in a list, as a row drawn and shown is.
    const list = { id: "discord-log" };
    const row = (...ids) => { const one = element("li", "discord-message"); one.ids = ids; one.parentNode = list; one.append(element("div", "meta")); return one; };
    const mark = createLinkedMark({
      rowsDrawn: () => state.rows,
      idsOf: (one) => one.ids,
      channel: () => state.channel,
      rowShown: () => state.shown,
      dismissed: (one) => { state.dismissed += 1; state.last = one; },
    });
    const marker = (one) => one.children.find((kid) => kid.className === "linked-marker");
    const linked = (one) => one.getAttribute("data-linked") === "true" && Boolean(marker(one));
    const [a, b, c] = [row("1"), row("2", "3"), row("4")];
    state.rows = [a, b, c];
    assert.equal(mark.linked(), null);
    mark.set("c1", "3");
    assert.deepStrictEqual(mark.linked(), { channel: "c1", id: "3" });
    assert.deepStrictEqual([linked(a), linked(b), linked(c)], [false, true, false], "the row holding the linked message is not the one marked");
    assert.equal(b.children[0], marker(b), "the note is not at the row's head");
    // After a reply's arrow and a thread's strip, which lead the row.
    const reply = row("3");
    reply.insertBefore(element("button", "thread-strip"), reply.children[0]);
    reply.insertBefore(element("button", "reply-jump"), reply.children[0]);
    mark.drawOn(reply);
    assert.deepStrictEqual(reply.children.map((kid) => kid.className), ["reply-jump", "thread-strip", "linked-marker", "meta"],
      "the note went ahead of the arrow or the strip");
    const words = marker(b).children;
    assert.equal(words[0].textContent, LINKED_MARK_WORDS.note);
    assert.equal(words[1].getAttribute("aria-label"), LINKED_MARK_WORDS.clear, "the × says nothing to a screen reader");
    // Drawn again: the row the list draws now holding it is marked, once; one no longer holding it is not.
    const again = row("2", "3");
    mark.drawOn(again);
    mark.drawOn(again);
    assert.equal(again.children.filter((kid) => kid.className === "linked-marker").length, 1, "a row drawn twice took two notes");
    b.ids = ["2"];
    mark.drawOn(b);
    assert.equal(linked(b), false, "a reused row that no longer holds the message kept the mark");
    b.ids = ["2", "3"];
    mark.drawOn(b, ["2", "3"]);
    assert.equal(linked(b), true);
    // Another channel's row with the same id is not the linked message.
    state.channel = "c2";
    const elsewhere = row("3");
    mark.drawOn(elsewhere);
    assert.equal(linked(elsewhere), false, "a message of the same id in another channel was marked");
    state.channel = "c1";
    // Another link moves it.
    mark.set("c1", "4");
    assert.deepStrictEqual([linked(a), linked(b), linked(again), linked(c)], [false, false, false, true], "the old mark stayed when a new link moved it");
    assert.equal(state.dismissed, 0, "another link moving the mark was taken for the reader putting it out");
    // Esc: only where the mark is on screen.
    state.shown = false;
    assert.equal(mark.clearOnEscape(), false, "Esc put out a mark out of sight");
    assert.equal(linked(c), true);
    state.shown = true;
    assert.equal(mark.clearOnEscape(), true);
    assert.equal(linked(c), false);
    assert.equal(mark.linked(), null);
    assert.equal(mark.clearOnEscape(), false, "a second Esc found a mark");
    assert.equal(state.dismissed, 1, "Esc putting the mark out was not said once");
    assert.deepStrictEqual(state.last, { channel: "c1", id: "4" }, "Esc said another message was put out");
    // The ×.
    mark.set("c1", "1");
    marker(a).children[1].listeners.find((one) => one.type === "click").listener({});
    assert.deepStrictEqual([linked(a), mark.linked()], [false, null], "the × did not put the mark out");
    assert.equal(state.dismissed, 2, "the × putting the mark out was not said");
    assert.equal(mark.clear(), false, "a mark already out was put out again");
    mark.set("c1", "1");
    mark.clear();
    assert.equal(state.dismissed, 2, "putting the mark out for the page (signing out) was taken for the reader's");
  } finally {
    globalThis.document = was;
  }
});

test("`#624 voice-page-modularity`: the view chips, the thread's Back and the picker reach what each names in the page's order, a touch on the picker answering nothing, and come down again", () => {
  const { mountChannelViewControls } = CHANNEL_VIEW;
  const log = [];
  const nodes = {};
  const target = (id) => (nodes[id] ||= { id, listeners: [],
    addEventListener(type, listener, options) { this.listeners.push({ type, listener }); log.push(`listen ${id} ${type}${options && options.passive ? " passive" : ""}`); },
    removeEventListener(type, listener) { this.listeners = this.listeners.filter((one) => one.type !== type || one.listener !== listener); } });
  const fire = (id, type) => nodes[id].listeners.filter((one) => one.type === type).map((one) => one.listener({ type }));
  const controls = mountChannelViewControls({
    lookup: (id) => target(id),
    changeView: (...args) => { log.push(`view ${args.join(" ")}`); return "changing"; },
    closeThread: (...args) => { log.push(`back ${args.length}`); return "closing"; },
    selectThread: (...args) => { log.push(`select ${args.length}`); return "selecting"; },
    refreshThreadDirectory: (...args) => { log.push(`refresh ${args.length}`); return "refreshing"; },
  });
  assert.deepStrictEqual(log, ["listen channel-view-main click", "listen channel-view-threads click", "listen channel-view-flat click",
    "listen thread-back click", "listen thread-select change", "listen thread-select focus", "listen thread-select pointerdown"],
    "a control was heard out of the page's order");
  log.length = 0;
  assert.deepStrictEqual(["main", "threads", "flat"].flatMap((view) => fire(`channel-view-${view}`, "click")), ["changing", "changing", "changing"]);
  assert.deepStrictEqual(fire("thread-back", "click"), ["closing"]);
  assert.deepStrictEqual(fire("thread-select", "change"), ["selecting"]);
  // The read goes on behind a touch: nothing waits on it.
  assert.deepStrictEqual([...fire("thread-select", "focus"), ...fire("thread-select", "pointerdown")], [undefined, undefined]);
  assert.deepStrictEqual(log, ["view main", "view threads", "view flat", "back 0", "select 0", "refresh 0", "refresh 0"]);
  controls.unmount();
  assert.ok(Object.values(nodes).every((one) => one.listeners.length === 0), "a listener outlived unmount");
});

test("`#624 voice-page-modularity`: the right column list's controls reach what each names in the page's order, answering what each answers, and come down again", () => {
  const { mountSideListControls } = CHANNEL_VIEW;
  const log = [];
  const nodes = {};
  const target = (id) => (nodes[id] ||= { id, listeners: [],
    addEventListener(type, listener, options) { this.listeners.push({ type, listener }); log.push(`listen ${id} ${type}${options && options.passive ? " passive" : ""}`); },
    removeEventListener(type, listener) { this.listeners = this.listeners.filter((one) => one.type !== type || one.listener !== listener); } });
  const fire = (id, type) => nodes[id].listeners.filter((one) => one.type === type).map((one) => one.listener({ type }));
  const act = (name) => (...args) => { log.push(`${name} ${args.length}`); return name; };
  const controls = mountSideListControls({
    lookup: (id) => target(id),
    loadOlder: act("older"), clearBacklog: act("clear"), jumpNewest: act("newest"), listScrolled: act("scrolled"),
  });
  assert.deepStrictEqual(log, ["listen load-older click", "listen clear-backlog click", "listen jump-newest click", "listen scroll-area scroll"]);
  log.length = 0;
  assert.deepStrictEqual([fire("load-older", "click"), fire("clear-backlog", "click"), fire("jump-newest", "click"), fire("scroll-area", "scroll")].flat(),
    ["older", "clear", "newest", "scrolled"]);
  assert.deepStrictEqual(log, ["older 0", "clear 0", "newest 0", "scrolled 0"], "an act was handed the event");
  controls.unmount();
  assert.ok(Object.values(nodes).every((one) => one.listeners.length === 0), "a listener outlived unmount");
});

test("`#624 voice-page-modularity`: the ways back reach the bookmark, the reading place (the left column's chip) and the reply, in the page's order, and come down again", () => {
  const { mountReadingJumps } = CHANNEL_VIEW;
  const log = [];
  const nodes = {};
  const target = (id) => (nodes[id] ||= { id, listeners: [],
    addEventListener(type, listener, options) { this.listeners.push({ type, listener }); log.push(`listen ${id} ${type}${options && options.passive ? " passive" : ""}`); },
    removeEventListener(type, listener) { this.listeners = this.listeners.filter((one) => one.type !== type || one.listener !== listener); } });
  const fire = (id) => nodes[id].listeners.filter((one) => one.type === "click").map((one) => one.listener({ type: "click" }));
  const act = (name) => (...args) => { log.push(`${name} ${args.length}`); return name; };
  const jumps = mountReadingJumps({ lookup: (id) => target(id), leftLookup: (id) => target(`left:${id}`),
    jumpToBookmark: act("bookmark"), jumpToUnread: act("unread"), jumpToReading: act("reading"), backToReply: act("reply"),
    clearBookmark: act("clear") });
  // The four ways back first, then the Bookmark chip's hold and its Clear popover (`#2229 bookmark-chip-clear-popover`).
  assert.deepStrictEqual(log, ["listen jump-bookmark click", "listen jump-unread click", "listen left:jump-reading click", "listen back-to-reply click",
    "listen jump-bookmark pointerdown", "listen jump-bookmark pointermove", "listen jump-bookmark pointerup", "listen jump-bookmark pointercancel",
    "listen jump-bookmark contextmenu", "listen bookmark-clear-button click", "listen bookmark-clear-popover keydown", "listen jump-bookmark keydown"]);
  log.length = 0;
  assert.deepStrictEqual([...fire("jump-bookmark"), ...fire("jump-unread"), ...fire("left:jump-reading"), ...fire("back-to-reply")], ["bookmark", "unread", "reading", "reply"]);
  assert.deepStrictEqual(log, ["bookmark 0", "unread 0", "reading 0", "reply 0"]);
  log.length = 0;
  assert.deepStrictEqual(fire("bookmark-clear-button"), ["clear"], "Clear bookmark did not take the existing clear path");
  assert.deepStrictEqual(log, ["clear 0"]);
  jumps.unmount();
  assert.ok(Object.values(nodes).every((one) => one.listeners.length === 0), "a listener outlived unmount");
});

test("`#624 voice-page-modularity`: what the page kept of its sends is read back in the page's order, the Done writes sent and handed over with the connection and the page, and the Undo and Forget buttons heard, then all come down", () => {
  const { mountKeptSends } = CHANNEL_VIEW;
  const log = [];
  const nodes = {};
  const target = (id) => (nodes[id] ||= { id, listeners: [],
    addEventListener(type, listener, options) { this.listeners.push({ type, listener }); log.push(`listen ${id} ${type}${options && options.passive ? " passive" : ""}`); },
    removeEventListener(type, listener) { this.listeners = this.listeners.filter((one) => one.type !== type || one.listener !== listener); } });
  const fire = (id, type) => nodes[id].listeners.filter((one) => one.type === type).map((one) => one.listener({ type }));
  const act = (name) => (...args) => { log.push(`${name} ${args.length}`); return name; };
  const was = globalThis.window;
  globalThis.window = target("window");
  try {
    const kept = mountKeptSends({
      lookup: (id) => target(id),
      loadReplyDrafts: act("reply drafts"), loadOwnPosts: act("own posts"), loadOutgoingMessages: act("outbox"),
      sendLeftOverInboxWrites: act("send done writes"), leaveInbox: act("hand over"), loadDismissedSends: act("dismissed"),
      renderDismissedSends: act("draw dismissed"), undoSendDismiss: act("undo send"), undoBookmarkRemoval: act("undo bookmark"),
      forgetDismissedSends: act("forget"),
    });
    assert.deepStrictEqual(log, ["reply drafts 0", "own posts 0", "outbox 0", "send done writes 0", "listen window online", "listen window pagehide",
      "dismissed 0", "draw dismissed 0", "listen undo-send-dismiss click", "listen undo-bookmark click", "listen forget-dismissed-sends click"],
      "read back or heard out of the page's order");
    log.length = 0;
    assert.deepStrictEqual([fire("window", "online"), fire("window", "pagehide"), fire("undo-send-dismiss", "click"),
      fire("undo-bookmark", "click"), fire("forget-dismissed-sends", "click")].flat(),
      ["send done writes", "hand over", undefined, "undo bookmark", "forget"], "a listener answered what its act did not");
    assert.deepStrictEqual(log, ["send done writes 0", "hand over 0", "undo send 0", "undo bookmark 0", "forget 0"]);
    kept.unmount();
    assert.ok(Object.values(nodes).every((one) => one.listeners.length === 0), "a listener outlived unmount");
  } finally {
    globalThis.window = was;
  }
});

test("`#624 voice-page-modularity`: the reply box's listeners are mounted in the page's order, each answering its own act, the size watcher fitted and stopped, then all come down", () => {
  const { mountReplyBox } = CHANNEL_VIEW;
  const log = [];
  const nodes = {};
  const target = (id) => (nodes[id] ||= { id, listeners: [],
    addEventListener(type, listener, options) { this.listeners.push({ type, listener }); log.push(`listen ${id} ${type}${options && options.passive ? " passive" : ""}`); },
    removeEventListener(type, listener) { this.listeners = this.listeners.filter((one) => one.type !== type || one.listener !== listener); } });
  const fire = (id, type, event = { type }) => nodes[id].listeners.filter((one) => one.type === type).map((one) => one.listener(event));
  const act = (name) => (...args) => { log.push(`${name} ${args.length}`); return name; };
  const watchers = [];
  const was = globalThis.document;
  globalThis.document = target("document");
  try {
    const box = mountReplyBox({
      lookup: (id) => target(id),
      leftLookup: (id) => target(`left:${id}`),
      canWatchSizes: () => true,
      sizeWatcher: (report) => { const watcher = { report, seen: [], disconnected: false,
        observe(node) { this.seen.push(node.id); log.push(`observe ${node.id}`); },
        disconnect() { this.disconnected = true; } };
        watchers.push(watcher); return watcher; },
      cancelReply: act("cancel"), answerReplyDiscard: act("discard"), draftChipAsk: act("chip"),
      sendReply: act("send"), onBoxKey: act("key"), watchBoxInsertions: (node) => log.push(`watch ${node.id}`),
      rememberDraft: act("remember"), renderReplyDestination: act("destination"),
      noteFocusLeaving: act("focus leaving"), noteFocusIn: act("focus in"), fitInlineRoom: act("fit"), pressViewSwitch: act("view"),
    });
    assert.deepStrictEqual(log, ["listen reply-cancel click", "listen reply-discard-yes click", "listen reply-discard-no click",
      "listen left:scroll-area scroll passive", "listen left:side-scroll scroll passive", "listen reply-send click", "listen reply-text keydown",
      "watch reply-text", "listen reply-branch change", "listen reply-to-main change", "listen reply-text input", "listen reply-compose focusout",
      "listen document focusin", "observe left:column-reply", "observe left:side-reply", "listen view-switch click"], "mounted out of the page's order");
    log.length = 0;
    fire("reply-cancel", "click"); fire("reply-discard-yes", "click"); fire("reply-discard-no", "click");
    fire("left:scroll-area", "scroll"); fire("left:side-scroll", "scroll"); fire("reply-send", "click");
    assert.deepStrictEqual(fire("reply-text", "keydown", { key: "Enter" }), ["key"], "the box's keys answered what its act did not");
    fire("reply-branch", "change"); fire("reply-to-main", "change"); fire("reply-text", "input"); fire("reply-compose", "focusout"); fire("document", "focusin"); fire("view-switch", "click");
    watchers[0].report();
    assert.deepStrictEqual(log, ["cancel 0", "discard 1", "discard 1", "chip 0", "chip 0", "send 0", "key 1", "remember 0",
      "destination 0", "destination 0", "remember 0", "focus leaving 1", "focus in 0", "view 0", "fit 0"]);
    box.unmount();
    assert.ok(Object.values(nodes).every((one) => one.listeners.length === 0), "a listener outlived unmount");
    assert.ok(watchers[0].disconnected, "the size watcher outlived unmount");
  } finally {
    globalThis.document = was;
  }
});

test("`#624 voice-page-modularity`: the reply box's discard answers carry their own values, and no size watcher is made where sizes cannot be watched", () => {
  const { mountReplyBox } = CHANNEL_VIEW;
  const seen = [];
  const nodes = {};
  const target = (id) => (nodes[id] ||= { id, listeners: [],
    addEventListener(type, listener) { this.listeners.push({ type, listener }); },
    removeEventListener(type, listener) { this.listeners = this.listeners.filter((one) => one.type !== type || one.listener !== listener); } });
  const fire = (id) => nodes[id].listeners.map((one) => one.listener({ type: "click" }));
  const idle = () => {};
  const was = globalThis.document;
  globalThis.document = target("document");
  try {
    const box = mountReplyBox({
      lookup: (id) => target(id), leftLookup: (id) => target(`left:${id}`),
      canWatchSizes: () => false,
      sizeWatcher: () => { throw new Error("a watcher was made where sizes cannot be watched"); },
      cancelReply: idle, answerReplyDiscard: (discard) => seen.push(discard), draftChipAsk: idle,
      sendReply: idle, onBoxKey: idle, watchBoxInsertions: idle, rememberDraft: idle,
      renderReplyDestination: idle, noteFocusLeaving: idle, noteFocusIn: idle, fitInlineRoom: idle, pressViewSwitch: idle,
    });
    fire("reply-discard-yes"); fire("reply-discard-no");
    assert.deepStrictEqual(seen, [true, false]);
    box.unmount();
    assert.ok(Object.values(nodes).every((one) => one.listeners.length === 0), "a listener outlived unmount");
  } finally {
    globalThis.document = was;
  }
});

test("quoteSelectionNow opens the quick reply for held words, and does nothing with none", () => {
  globalThis.document = { documentElement: { clientWidth: 800 } };
  globalThis.window = { innerHeight: 800, visualViewport: undefined };
  const { createQuoting } = CHANNEL_VIEW;
  const el = (extra = {}) => ({
    style: {}, hidden: true, textContent: "", value: "",
    getBoundingClientRect: () => ({ top: 0, bottom: 40, left: 0, right: 300, width: 300, height: 40 }),
    focus() {}, ...extra,
  });
  const byIdMap = new Map();
  for (const id of ["quick-reply", "quick-reply-quote", "quick-reply-text", "quick-reply-state",
    "quick-reply-to-main", "quick-reply-to-main-row",
    "selection-chip-row", "selection-chip", "selection-chip-dismiss", "read-steer-quote", "scroll-area", "side-scroll", "discord-log"]) {
    byIdMap.set(id, el(id === "quick-reply-to-main" ? { checked: false } : {}));
  }
  const quoting = createQuoting({
    byId: (id) => byIdMap.get(id),
    inputKind: () => "touch",
    drawReplyLabel() {},
    selectedChannelId: () => "c1",
    replyRoute: () => ({ thread: null, branch: null, into: null, unknown: false, removed: false }),
    readOnly: () => false,
    replyMarksRead: () => null,
    queueOutgoingMessage: async () => {},
    toStream() {},
    drafts: { get: () => undefined, set() {}, delete() {}, save: () => true },
    noteDraft() {},
    mentionPicksFor: () => [], mentionPicksDelete() {}, mentionPicksMove() {},
    closed() {},
  });
  assert.equal(quoting.quoteSelectionNow(), false, "q with nothing held did something");
  const row = el({ messages: [{ id: "m1" }], replyButton: el({ isConnected: true }) });
  quoting.holdQuote({ row, button: row.replyButton, text: "held words", timer: null });
  assert.equal(quoting.quoteSelectionNow(), true, "q with held words did not open the quick reply");
  assert.equal(quoting.quickReplyOpen(), true);
  assert.equal(byIdMap.get("quick-reply-quote").textContent, "held words");
});

test("#2195 vibe-talk-wtf-chip-orphan-lifecycle: clearing the held quote hides WTF? with the chip group", () => {
  globalThis.document = { documentElement: { clientWidth: 800 } };
  globalThis.window = { innerHeight: 800, visualViewport: undefined };
  const { createQuoting } = CHANNEL_VIEW;
  const el = (extra = {}) => ({
    style: {}, hidden: false, textContent: "", value: "",
    getBoundingClientRect: () => ({ top: 0, bottom: 40, left: 0, right: 300, width: 300, height: 40 }),
    focus() {}, ...extra,
  });
  const byIdMap = new Map();
  for (const id of ["quick-reply", "quick-reply-quote", "quick-reply-text", "quick-reply-state",
    "quick-reply-to-main", "quick-reply-to-main-row",
    "selection-chip-row", "selection-chip", "selection-chip-dismiss", "selection-chip-wtf", "read-steer-quote", "scroll-area", "side-scroll", "discord-log"]) {
    byIdMap.set(id, el(id === "quick-reply-to-main" ? { checked: false } : {}));
  }
  const quoting = createQuoting({
    byId: (id) => byIdMap.get(id),
    inputKind: () => "touch",
    drawReplyLabel() {},
    selectedChannelId: () => "c1",
    replyRoute: () => ({ thread: null, branch: null, into: null, unknown: false, removed: false }),
    readOnly: () => false,
    replyMarksRead: () => null,
    queueOutgoingMessage: async () => {},
    toStream() {},
    drafts: { get: () => undefined, set() {}, delete() {}, save: () => true },
    noteDraft() {},
    mentionPicksFor: () => [], mentionPicksDelete() {}, mentionPicksMove() {},
    closed() {},
  });
  const row = el({ messages: [{ id: "m1" }], replyButton: el({ isConnected: true }) });
  quoting.holdQuote({ row, button: row.replyButton, text: "held words", timer: null });
  quoting.holdQuote(null);
  assert.equal(byIdMap.get("selection-chip-wtf").hidden, true, "WTF? was left standing alone");
  assert.equal(byIdMap.get("selection-chip").hidden, true);
  assert.equal(byIdMap.get("selection-chip-dismiss").hidden, true);
});

test("`#624 voice-page-modularity`: the two columns are made fresh, each with its own records, the right one a list not from cards", () => {
  const { createColumns, COLUMN_IDS } = CHANNEL_VIEW;
  let made = 0;
  const fresh = () => ({ n: ++made });
  const columns = createColumns({
    older: fresh, arrows: fresh, load: fresh, entry: fresh, pins: fresh, tools: fresh,
    filter: fresh, list: fresh, rows: fresh, selection: (view = "thread") => ({ view }), composer: fresh,
    done: fresh, place: fresh, gather: fresh,
  });
  assert.equal(columns.main.name, "main");
  assert.equal(columns.side.name, "side");
  assert.deepStrictEqual([columns.side.mode, columns.side.fromCards, columns.side.left], ["list", false, false]);
  assert.equal(columns.main.selection.view, "main");
  assert.equal(columns.side.selection.view, "thread");
  assert.notEqual(columns.main.older, columns.side.older, "the columns shared a record");
  assert.equal(made, 26, "a field group was made twice or not at all");
  assert.equal(COLUMN_IDS["scroll-area"], "side-scroll");
  assert.equal(COLUMN_IDS["column-reply"], "side-reply");
});

test("`#624 voice-page-modularity`: the reply session routes, words the destination, and sends a ticked Post to main top-level with its answer kept", async () => {
  const { createReplySession } = CHANNEL_VIEW;
  const log = [];
  const queued = [];
  const elements = {};
  const element = (id) => (elements[id] ||= { id, checked: false, hidden: false, value: "", textContent: "", children: [],
    classList: { contains: () => false }, setAttribute() {}, getAttribute: () => null, focus() {}, append() {},
    getBoundingClientRect: () => ({ top: 0, bottom: 10 }) });
  const message = { id: "m1", author: "Ann", thread: { is_root: true } };
  const defaults = {
    el: element, leftEl: element,
    mainColumn: { name: "main", composer: { key: "" } },
    columns: { main: { name: "main", composer: { key: "" } }, side: { name: "side", composer: { key: "" } } },
    columnWork: { active: () => ({ name: "main", composer: { key: "" } }), side: () => false },
    inColumn: (_c, act) => act(), eachColumn: (act) => act({ name: "main" }), inThisColumn: (fn) => fn,
    screens: { screen: () => "main", view: () => "discord" },
    selection: () => ({ view: "main", threadId: null }),
    selectedChannelId: () => "C1",
    channelStore: { current: () => ({ scope: "", threads: new Map(), unplaced: new Map(), messages: [] }) },
    providerFacts: { threading: () => true },
    threadOf: () => "t1", heldThreadRecord: () => ({ id: "t1", is_root: true }),
    unansweredThread: () => false, channelRepliesInThread: () => false, removedUpstream: () => false,
    threadReplies: () => ({ count: 2 }), openThreadRootId: () => null,
    knownChannel: () => ({ writable: true }), setStatus: (t) => log.push(`status:${t}`),
    nudge: (scroller, delta) => { scroller.scrollTop += delta; }, intoView: (element, block, inline) => { if (typeof element.scrollIntoView === "function") element.scrollIntoView(inline === undefined ? { block } : { block, inline }); },
    setTextIfChanged() {}, setHiddenIfChanged() {},
    replyDrafts: { get: () => "", set() {}, delete() {}, has: () => false, ids: () => [], startsThread: () => false, setStartsThread() {}, save: () => true, load() {} },
    draftLedger: { has: () => false, touch() {}, drop() {}, save() {} },
    draftQueries: { draftsHere: () => [], draftsEverywhere: () => [], draftHeld: () => false, draftLive: () => null },
    draftRound: { next: () => null }, replySight: { keep() {}, crossed: () => false },
    quoteOwner: () => ({ quickDraftMessage: () => "", quickReplyOpenKey: () => null, quickReplyKey: (c, id, q) => `${c}\n${id}\n${q}`, quickReplyOpen: () => false, openQuickDraft() {}, openSentenceReply() {}, closeQuickReply() {} }),
    mentionPicksFor: () => [], mentionPicksDelete() {}, mentionPicksMove() {},
    dictation: { stop() {}, quietKeyboard() {}, start() {}, showKeyboard() {} },
    queueOutgoingMessage: (entry) => { queued.push(entry); return Promise.resolve(); },
    replyMarksRead: () => null, quoteBlock: (q) => q, fitGrowingBox() {}, scheduleBackSync: () => log.push("back"),
    markCardBesideReply() {}, voiceTranscript: () => ({ markCardBesideReply() {} }),
    gatherState: () => ({ gathered: null }), gatheredParent: () => null, putRepliesBack() {},
    rowsChosen: () => false, renderChannelRows() {}, renderScrollTools() {}, renderOutgoingEverywhere() {},
    renderOutgoingMessages() {}, outbox: { storageOkay: () => true, values: () => [] },
    openThread() {}, closeThread() {}, jumpToMessageLink: () => Promise.resolve(),
    focusAtEnd() {}, focusList() {}, followFoot() {}, restoreScroll() {}, captureScroll: () => null,
    atBottom: () => true, shownNode: () => true, sideShowing: () => false, sideColumnUp: () => false, channelInSight: () => true,
    layoutShown: { columns: () => false }, pinsView: () => ({ only: false }),
    channelContexts: { values: () => [] }, rowMessages: () => [message], idsOf: () => ["m1"],
    rowShown: () => true, paneRowFor: () => null, nodeWithin: () => false, paneColumn: () => null,
    gatherReport: () => ({ gathered: 0 }), channelContextKey: () => "k", repliesTo: () => new Set(),
    focusLost: () => false, isComposer: () => false,
    channelPane: {}, sidePane: {}, rowIn: () => null,
  };
  const session = createReplySession(defaults);
  const route = session.replyRoute(message, true);
  assert.equal(route.into, "t1", "an answered thread was not routed into");
  session.replyState.routing = route;
  session.replyState.target = message;
  session.replyState.channelId = "C1";
  session.renderReplyDestination();
  assert.equal(elements["reply-destination"].textContent,
    "Posts in this message's thread, as you chose. It has a reply already, so yours will not be the first.");
  element("reply-to-main-row").hidden = false;
  element("reply-to-main").checked = true;
  session.renderReplyDestination();
  assert.equal(elements["reply-destination"].textContent,
    "Posts in the main channel as a new thread, as a reply to this message.");
  // `#3359` review: holds nest in the session itself. A nested destination's
  // ask — and any redraw's — is suppressed while an outer hold stands, the
  // outermost finally asks whatever happened, and the at-once ask spends the
  // typing a suppressed layout hand-off left to it. No list here draws the
  // message, so ready and typing are exactly what the count decides.
  const wasDocument = globalThis.document;
  globalThis.document = { activeElement: null };
  try {
    session.replyState.pending = { id: "m1", typing: true, ready: true };
    const landed = session.holdingPendingReply(() => {
      assert.equal(session.replyState.pending.ready, false, "the outer hold left the reply ready");
      const inner = session.holdingPendingReply(() => {
        assert.equal(session.reopenPendingReply({ destinationDrawn: true }), false,
          "a nested destination asked in a place the arrival was only passing through");
        assert.equal(session.reopenPendingReply(), false, "a redraw asked under a standing hold");
        return "inner";
      });
      assert.equal(inner, "inner");
      assert.deepStrictEqual(session.replyState.pending, { id: "m1", typing: true, ready: false },
        "releasing the inner hold made the reply ready, or spent its typing");
      return "outer";
    });
    assert.equal(landed, "outer");
    assert.deepStrictEqual(session.replyState.pending, { id: "m1", typing: false, ready: true },
      "the outermost hold didn't ask, or a later redraw would take the keys");
    // A throw still asks and leaves no count behind.
    session.replyState.pending.typing = true;
    assert.throws(() => session.holdingPendingReply(() => { throw new Error("on the way"); }), /on the way/);
    assert.deepStrictEqual(session.replyState.pending, { id: "m1", typing: false, ready: true });
    assert.equal(session.reopenPendingReply(), true, "a throw stranded the hold count");
    // A reply a layout puts away inside the scope waits under the same count,
    // and one put down inside it isn't revived by the finally.
    session.replyState.pending = null;
    session.holdingPendingReply(() => { session.replyState.pending = { id: "m1", typing: true, ready: false }; });
    assert.deepStrictEqual(session.replyState.pending, { id: "m1", typing: false, ready: true });
    session.holdingPendingReply(() => { session.replyState.pending = null; });
    assert.equal(session.replyState.pending, null, "the finally revived a reply chosen views put down");
  } finally {
    session.replyState.pending = null;
    globalThis.document = wasDocument;
  }
  element("reply-text").value = "promoted";
  await session.sendReply();
  // `#3470 vibe-talk-system-messages`: the destination forgets the thread, and the mark
  // doesn't. Post-to-main doesn't join t1, so nothing surfaces it, which is exactly the
  // send whose provider mark needs the guard.
  assert.deepStrictEqual(queued, [{ channel: "C1", threadId: null, postToMain: true, replyTo: "m1",
    text: "promoted", marksRead: null, marksReadThread: "t1" }], "the ticked send did not go top-level with its answer kept");
});

/**
 * `#3470 vibe-talk-system-messages`: the two columns, the channel store, the held
 * thread record, the reply session and quoting, wired as the page wires them, on
 * plain stand-in nodes. `threadOf` and `heldThreadRecord` are the page's own over
 * one canon, so a summary-only root's copy names no thread here exactly as it
 * doesn't on the page; nothing in the harness makes the two agree.
 */
async function replyRoutePage() {
  const { createColumns, createColumnStateAccess, createColumnWork, createChannelViews,
    createQuoting, createReplySession, freshComposerState, freshSelection, idsOf, rowMessages } = CHANNEL_VIEW;
  const { createChannelStore, threadOf } = await moduleForTests("src/core/channels/index.ts");
  const group = () => ({});
  const columns = createColumns({
    older: group, arrows: group, load: group, entry: group, pins: group, tools: group,
    filter: group, list: group, rows: group, selection: (view) => freshSelection(view),
    composer: () => freshComposerState(), done: group, place: group, gather: group,
  });
  columns.side.mode = "thread";
  const columnWork = createColumnWork(columns);
  const { inColumn } = columnWork;
  const { selection } = createColumnStateAccess(columnWork);
  const store = createChannelStore();
  store.open("C1");
  let channel = "C1";
  const elements = {};
  const element = (id) => (elements[id] ||= { id, checked: false, hidden: false, value: "", textContent: "",
    children: [], parentNode: null, scrollTop: 0, scrollHeight: 100, clientHeight: 100,
    style: { getPropertyValue: () => "", removeProperty() {} }, classList: { contains: () => false },
    attrs: new Map(), setAttribute(k, v) { this.attrs.set(k, String(v)); },
    getAttribute(k) { return this.attrs.get(k) ?? null; }, hasAttribute(k) { return this.attrs.has(k); },
    removeAttribute(k) { this.attrs.delete(k); },
    toggleAttribute(k, on) { if (on) this.attrs.set(k, ""); else this.attrs.delete(k); },
    focus() {}, blur() {}, append() {}, setSelectionRange() {},
    getBoundingClientRect: () => ({ top: 0, bottom: 40, left: 0, right: 300, width: 300, height: 40 }) });
  element("discord-log").parentNode = element("pane-discord");
  const views = createChannelViews({
    deviceStorage: () => ({ getItem: () => null, setItem() {}, removeItem() {} }),
    channelCanon: () => store.current(), selectedChannelId: () => channel, threadOf,
    heldMessage: (id) => store.current().messages.find((held) => String(held.id) === String(id)) || null,
    providersSize: () => 0, providerOfChannel: () => null, repliesInThreadCapability: () => false,
  });
  const queued = [];
  const drafts = new Map();
  const starts = new Set();
  const gathered = { gathered: null };
  const pane = (id) => ({ scroller: () => element(id), head: () => 0, foot: () => 100 });
  let quoting = null;
  const session = createReplySession({
    el: element, leftEl: element, mainColumn: columns.main, columns, columnWork, inColumn,
    eachColumn: (act) => { inColumn(columns.main, act); inColumn(columns.side, act); },
    inThisColumn: (fn) => fn,
    screens: { screen: () => "main", view: () => "discord" },
    selection, selectedChannelId: () => channel, channelStore: store,
    providerFacts: { threading: () => true },
    threadOf, heldThreadRecord: views.heldThreadRecord,
    unansweredThread: (message, record) => !(Number(record.reply_count) > 0) &&
      !store.current().messages.some((held) => threadOf(held) === String(record.id) && String(held.id) !== String(message.id)),
    channelRepliesInThread: views.channelRepliesInThread,
    removedUpstream: (id) => store.current().channel === channel && store.current().removed.has(String(id)),
    threadReplies: views.threadReplies, openThreadRootId: () => null,
    knownChannel: () => ({ writable: true }), setStatus() {}, nudge() {}, intoView() {},
    setTextIfChanged: (node, text) => { node.textContent = text; },
    setHiddenIfChanged: (node, hidden) => { node.hidden = hidden; },
    replyDrafts: { get: (id) => drafts.get(id), set: (id, text) => drafts.set(id, text),
      delete: (id) => drafts.delete(id), has: (id) => drafts.has(id), ids: () => [...drafts.keys()],
      startsThread: (id) => starts.has(id),
      setStartsThread: (id, on) => { if (on) starts.add(id); else starts.delete(id); },
      save: () => true, load() {} },
    draftLedger: { has: () => false, touch() {}, drop() {}, save() {} },
    draftQueries: { draftsHere: () => [], draftsEverywhere: () => [], draftHeld: () => false, draftLive: () => null },
    draftRound: { next: () => null }, replySight: { keep() {}, crossed: () => false },
    quoteOwner: () => quoting,
    dictation: { stop() {}, quietKeyboard() {}, start() {}, showKeyboard() {} },
    sideColumnUp: () => true, channelInSight: () => true,
    queueOutgoingMessage: (entry) => { queued.push(entry); return Promise.resolve(); },
    mentionPicksFor: () => [], mentionPicksDelete() {}, mentionPicksMove() {},
    replyMarksRead: (target) => String(target.id), quoteBlock: (quote) => `> ${quote}\n\n`,
    fitGrowingBox() {}, scheduleBackSync() {}, markCardBesideReply() {},
    gatherState: () => gathered, gatheredParent: () => null, putRepliesBack() {}, rowsChosen: () => false,
    renderChannelRows() {}, renderScrollTools() {}, renderOutgoingEverywhere() {}, renderOutgoingMessages() {},
    outbox: { storageOkay: () => true, values: () => [] }, closeThread() {},
    jumpToMessageLink: async () => true, jumpToDrawnMessage: async () => true,
    jumpToThread: async () => true, jumpToChannel: async () => true, openDraftsList() {},
    jumpToMessageInPlace: async () => true, openReadRun() {}, focusAtEnd() {}, focusList() {},
    followFoot() {}, atBottom: () => false, restoreScroll() {}, captureScroll: () => null,
    shownNode: () => true, sideShowing: () => true, pinsView: () => ({ only: false }),
    channelContexts: { values: () => [] }, rowMessages, idsOf,
    channelPane: pane("scroll-area"), sidePane: pane("side-scroll"), rowShown: () => true,
    paneRowFor: () => null, nodeWithin: () => false, paneColumn: () => null,
    layoutShown: { columns: () => true }, gatherReport: () => ({ gathered: 0 }),
    channelContextKey: () => "k", focusLost: () => false, isComposer: () => false,
    repliesTo: () => new Set(), rowIn: () => null,
  });
  const quickDrafts = new Map();
  quoting = createQuoting({
    byId: element, inputKind: () => "touch", drawReplyLabel() {},
    selectedChannelId: () => channel,
    replyRoute: (message, bound, opened) => session.replyRoute(message, bound, opened),
    readOnly: () => false, replyMarksRead: (message) => String(message.id),
    queueOutgoingMessage: async (entry) => { queued.push(entry); },
    toStream() {}, drafts: { get: (key) => quickDrafts.get(key), set: (key, text) => quickDrafts.set(key, text),
      delete: (key) => quickDrafts.delete(key), save: () => true },
    noteDraft() {}, mentionPicksFor: () => [], mentionPicksDelete() {}, mentionPicksMove() {}, closed() {},
  });
  return { columns, inColumn, store, session, quoting, queued, element, threadOf, views,
    canon: () => store.current(),
    show(column, view, threadId = null) { column.selection.view = view; column.selection.threadId = threadId; },
    moveChannel(next) { channel = next; store.open(next); },
    sent: () => queued.map(({ channel: where, threadId, replyTo, marksRead, marksReadThread, placement, postToMain }) =>
      ({ channel: where, threadId, replyTo, marksRead, marksReadThread,
        placement: placement ?? null, postToMain: postToMain ?? false })) };
}

/** Run `act` with the window the floating box and the dock measure against. */
async function withReplyWindow(act) {
  const was = { document: globalThis.document, window: globalThis.window };
  globalThis.document = { documentElement: { clientWidth: 800 }, activeElement: null };
  globalThis.window = { innerHeight: 800, visualViewport: undefined, document: globalThis.document };
  try { return await act(); } finally { globalThis.document = was.document; globalThis.window = was.window; }
}

test("`#3470 vibe-talk-system-messages`: a background thread read can't settle an unknown reply onto its thread", async () => {
  await withReplyWindow(async () => {
    // Main holds a message the stream left unplaced, and the right column is
    // reading an ordinary thread. Every read redraws the navigation inside its
    // own column, which is exactly the call made here in the right one.
    const page = await replyRoutePage();
    const answer = { id: "sys-answer", author: "bot" };
    page.canon().messages = [answer];
    page.canon().unplaced.add("sys-answer");
    page.show(page.columns.side, "thread", "ordinary-X");
    page.session.openReply([answer]);
    assert.deepStrictEqual(
      [page.session.replyState.routing.unknown, page.session.replyState.routing.thread], [true, null]);
    page.inColumn(page.columns.side, () => page.session.followReplyStore());
    assert.deepStrictEqual(
      [page.session.replyState.routing.unknown, page.session.replyState.routing.thread], [true, null],
      "the right column's read settled Main's unknown reply onto its thread");
    // The reply's own column moving since wouldn't do it either: the route
    // captured the view the reader acted in, not merely which column it was.
    page.show(page.columns.main, "thread", "ordinary-X");
    page.inColumn(page.columns.side, () => page.session.followReplyStore());
    page.element("reply-text").value = "answer";
    await page.session.sendReply();
    assert.deepStrictEqual(page.sent(), [{ channel: "C1", threadId: null, replyTo: "sys-answer",
      marksRead: "sys-answer", marksReadThread: null, placement: "unknown", postToMain: false }],
      "the send lost its placement, or named another thread as the mark's guard");

    // A read that genuinely places it still settles it, in that same redraw.
    const placed = await replyRoutePage();
    placed.canon().messages = [answer];
    placed.canon().unplaced.add("sys-answer");
    placed.show(placed.columns.side, "thread", "ordinary-X");
    placed.session.openReply([answer]);
    placed.canon().messages = [{ ...answer, thread: { id: "weekly", is_root: false } }];
    placed.canon().unplaced.delete("sys-answer");
    placed.inColumn(placed.columns.side, () => placed.session.followReplyStore());
    placed.element("reply-text").value = "answer";
    await placed.session.sendReply();
    assert.deepStrictEqual(placed.sent(), [{ channel: "C1", threadId: "weekly", replyTo: "sys-answer",
      marksRead: "sys-answer", marksReadThread: "weekly", placement: null, postToMain: false }],
      "a placement the store learnt didn't take effect");

    // The control: a reply opened inside a thread view posts in that thread,
    // for a member no read has placed and for the thread's own summary root.
    for (const [message, arrange] of [
      [{ id: "member", author: "ada" }, (one) => one.canon().unplaced.add("member")],
      [{ id: "root1", author: "bot" }, (one) => { one.canon().threads =
        [{ id: "ordinary-X", root: { id: "root1" }, reply_count: 3, reply_count_exact: true }]; }],
    ]) {
      const inside = await replyRoutePage();
      inside.canon().messages = [message];
      arrange(inside);
      inside.show(inside.columns.side, "thread", "ordinary-X");
      inside.inColumn(inside.columns.side, () => inside.session.openReply([message]));
      inside.show(inside.columns.side, "thread", "weekly");
      inside.session.followReplyStore();
      inside.element("reply-text").value = "answer";
      await inside.session.sendReply();
      assert.deepStrictEqual(inside.sent(), [{ channel: "C1", threadId: "ordinary-X", replyTo: message.id,
        marksRead: message.id, marksReadThread: "ordinary-X", placement: null, postToMain: false }],
        `a reply opened in a thread view didn't post there for ${message.id}`);
    }

    // Its neighbours keep working: a ticked new thread somebody answers first
    // becomes a reply in that same thread, whichever column redraws.
    const branch = await replyRoutePage();
    const root = { id: "root1", author: "ada" };
    branch.canon().messages = [root];
    branch.canon().threads = [{ id: "weekly", root: { id: "root1" }, reply_count: 0, reply_count_exact: true }];
    branch.show(branch.columns.side, "thread", "ordinary-X");
    branch.session.openReply([root]);
    assert.equal(branch.session.replyState.routing.branch, "weekly");
    branch.element("reply-branch").checked = true;
    branch.canon().threads[0].reply_count = 1;
    branch.inColumn(branch.columns.side, () => branch.session.followReplyStore());
    branch.element("reply-text").value = "answer";
    await branch.session.sendReply();
    assert.deepStrictEqual(branch.sent(), [{ channel: "C1", threadId: "weekly", replyTo: "root1",
      marksRead: "root1", marksReadThread: "weekly", placement: null, postToMain: false }]);
  });
});

test("`#3470 vibe-talk-system-messages`: a quoted reply keeps the route opening decided, whatever selection Send runs under", async () => {
  await withReplyWindow(async () => {
    const quote = async (page, message, column, beforeSend) => {
      const row = { messages: [message], parentNode: null,
        getBoundingClientRect: () => ({ top: 0, bottom: 40, left: 0, right: 300, width: 300, height: 40 }) };
      page.inColumn(column, () => page.quoting.openSentenceReply(row, String(message.id), "quoted words", null));
      assert.equal(page.quoting.quickReplyOpen(), true, "the box didn't open");
      beforeSend(page);
      page.element("quick-reply-text").value = "my answer";
      await page.quoting.sendQuickReply();
      return page.sent();
    };
    const moveToX = (page) => { page.show(page.columns.main, "thread", "ordinary-X");
      page.show(page.columns.side, "thread", "ordinary-X"); };
    const summaryRoot = async () => {
      const page = await replyRoutePage();
      const root = { id: "root1", author: "bot" };
      page.canon().messages = [root];
      page.canon().threads = [{ id: "weekly", root: { id: "root1" }, reply_count: 3, reply_count_exact: true }];
      // The premise the author's fixtures couldn't show: the copy names nothing.
      assert.equal(page.threadOf(root), null);
      assert.equal(page.views.heldThreadRecord(root).id, "weekly");
      return { page, root };
    };

    // A summary-only root: only the held summary names its thread, so nothing
    // but the captured route protects the destination or the guard.
    {
      const { page, root } = await summaryRoot();
      assert.deepStrictEqual(await quote(page, root, page.columns.main, moveToX),
        [{ channel: "C1", threadId: "weekly", replyTo: "root1", marksRead: "root1",
          marksReadThread: "weekly", placement: null, postToMain: false }]);
    }
    // Post to main stays post to main, and its mark still names the weekly
    // thread the send doesn't join.
    {
      const { page, root } = await summaryRoot();
      assert.deepStrictEqual(await quote(page, root, page.columns.main, (one) => {
        moveToX(one); one.element("quick-reply-to-main").checked = true;
      }), [{ channel: "C1", threadId: null, replyTo: "root1", marksRead: "root1",
        marksReadThread: "weekly", placement: null, postToMain: true }]);
    }
    // A pin or a search hit drawn while another thread is selected stands in
    // its own thread even at open, because its record contradicts the view.
    {
      const { page, root } = await summaryRoot();
      moveToX(page);
      assert.deepStrictEqual((await quote(page, root, page.columns.main, () => {}))[0].threadId, "weekly");
    }

    // An unplaced message keeps its placement, and names no guard at all.
    const unplaced = await replyRoutePage();
    const answer = { id: "sys-answer", author: "bot" };
    unplaced.canon().messages = [answer];
    unplaced.canon().unplaced.add("sys-answer");
    assert.deepStrictEqual(await quote(unplaced, answer, unplaced.columns.main, moveToX),
      [{ channel: "C1", threadId: null, replyTo: "sys-answer", marksRead: "sys-answer",
        marksReadThread: null, placement: "unknown", postToMain: false }]);

    // One the store places while the box stands open still places, since Send
    // reads the store's facts afresh with the captured view.
    const learnt = await replyRoutePage();
    learnt.canon().messages = [answer];
    learnt.canon().unplaced.add("sys-answer");
    assert.deepStrictEqual(await quote(learnt, answer, learnt.columns.main, (page) => {
      page.canon().messages = [{ ...answer, thread: { id: "weekly", is_root: false } }];
      page.canon().unplaced.delete("sys-answer");
      moveToX(page);
    }), [{ channel: "C1", threadId: "weekly", replyTo: "sys-answer", marksRead: "sys-answer",
      marksReadThread: "weekly", placement: null, postToMain: false }]);

    // A placed message keeps its thread, destination included.
    const placed = await replyRoutePage();
    const member = { id: "a1", author: "bot", thread: { id: "weekly", is_root: false } };
    placed.canon().messages = [member];
    assert.deepStrictEqual(await quote(placed, member, placed.columns.main, moveToX),
      [{ channel: "C1", threadId: "weekly", replyTo: "a1", marksRead: "a1",
        marksReadThread: "weekly", placement: null, postToMain: false }]);

    // The control, and the shape React really has: the box opens in the right
    // column's thread on a member no record places, and Send runs in the left.
    const inside = await replyRoutePage();
    const bare = { id: "member", author: "ada" };
    inside.canon().messages = [bare];
    inside.canon().unplaced.add("member");
    inside.show(inside.columns.side, "thread", "ordinary-X");
    assert.deepStrictEqual(await quote(inside, bare, inside.columns.side, (page) =>
      page.show(page.columns.main, "thread", "weekly")),
      [{ channel: "C1", threadId: "ordinary-X", replyTo: "member", marksRead: "member",
        marksReadThread: "ordinary-X", placement: null, postToMain: false }]);

    // Another channel's store isn't consulted about this message, even where
    // it holds the same id in a thread of its own.
    const moved = await replyRoutePage();
    moved.canon().messages = [answer];
    moved.canon().unplaced.add("sys-answer");
    assert.deepStrictEqual(await quote(moved, answer, moved.columns.main, (page) => {
      page.moveChannel("C2");
      page.canon().messages = [{ ...answer, thread: { id: "ordinary-X", is_root: false } }];
      moveToX(page);
    }), [{ channel: "C1", threadId: null, replyTo: "sys-answer", marksRead: "sys-answer",
      marksReadThread: null, placement: "unknown", postToMain: false }]);

    // A removal the store learns meanwhile still refuses the send.
    const gone = await replyRoutePage();
    gone.canon().messages = [answer];
    gone.canon().unplaced.add("sys-answer");
    assert.deepStrictEqual(await quote(gone, answer, gone.columns.main, (page) => {
      page.canon().removed.set("sys-answer", 1); moveToX(page);
    }), [], "a quoted reply to a message removed since it opened went out");
  });
});

test("`#624 voice-page-modularity`: a reply that did not go is reported in the column it was sent from, and the unseen one is let go when it goes", () => {
  const { createColumnReplies } = CHANNEL_VIEW;
  const log = [];
  const entries = new Map();
  const main = { name: "main" };
  const side = { name: "side" };
  const owner = createColumnReplies({
    el: () => ({ hidden: false, children: [{ getAttribute: () => "e1" }] }),
    outbox: { has: (id) => entries.has(id), get: (id) => entries.get(id) },
    retryOf: () => null, retryPending: () => false,
    inPlaceDrawn: () => undefined, layoutColumns: () => true,
    isSide: (c) => c === side, isMain: (c) => c === main, sideShowing: () => true,
    inColumn: (_c, act) => act(), columnKey: (c) => c.name,
    activeColumn: () => side, setStatus: (t) => log.push(t), renderJumpNewest: () => log.push("jump"),
  });
  const failed = { id: "e1", state: "failed", postedCount: 0 };
  entries.set("e1", failed);
  owner.columnReplies.set("e1", side);
  owner.reportColumnReply(failed);
  assert.deepStrictEqual(log, ["Your reply was not sent. Retry is at the foot of the right column.", "jump"]);
  assert.equal(owner.unseenColumnReply(), failed, "the unseen reply in the active column was not the failed one");
  owner.reportColumnReply({ id: "e1", state: "sent", postedCount: 1 });
  entries.delete("e1");
  assert.equal(owner.columnReplies.has("e1"), false, "a sent reply kept its column");
  assert.equal(owner.unseenColumnReply(), null);
});

test("`#624 voice-page-modularity`: a column's reply arrows start fresh, and a landed row is put out by the next landing", () => {
  const { createReplyArrows, freshReplyArrows } = CHANNEL_VIEW;
  const active = freshReplyArrows();
  assert.deepStrictEqual(active, { back: null, landed: null, tap: null, settling: null, held: 0, owed: false, countsDrawn: false });
  const log = [];
  const rows = new Map();
  const owner = createReplyArrows({
    el: (id) => (id === "discord-log" ? { children: [...rows.values()] } : id === "scroll-area" ? { hidden: false, children: [], scrollTop: 0, clientHeight: 100, getBoundingClientRect: () => ({ top: 0, bottom: 100, height: 100 }) } : { hidden: true, children: [] }),
    leftEl: () => ({ hidden: true, getBoundingClientRect: () => ({ top: 0, bottom: 0, height: 0 }) }),
    inThisColumn: (fn) => fn,
    guardQuietly: (fn) => fn,
    gatherFromReply: () => log.push("gather"),
    filterState: () => ({ hold: null }),
    endFilterWalk: () => {}, endSearchWalks: () => {},
    selectLanded: (row) => log.push(`select:${row.getAttribute("data-id")}`),
    setSearchOpen: () => {}, openReadRun: () => {}, renderScrollTools: () => log.push("tools"),
    nudge: (area, delta) => { area.scrollTop += delta; },
    setStatus: (text) => log.push(text),
    channelContextKey: () => "ctx",
    heldMessage: () => null,
    inView: () => false,
    selection: () => ({ view: "main", threadId: null }),
    threading: () => true,
    olderPages: () => ({ moreAbove: false, cursor: null }),
    viewKey: () => "main",
    channelCanon: () => ({ views: new Map() }),
    selectedChannelId: () => "C1",
    changeChannelView: async () => {},
    channelReadsBusy: () => false,
    loadOlder: () => null,
    walkCursorOwed: () => false,
    hidingRead: () => false,
    timelineMessages: () => [],
    hiddenEmpty: () => false,
    readHiding: () => false,
    layoutColumns: () => false,
    columnSteps: () => ({ pause: () => {}, resume: () => {} }),
    activeArrows: () => active,
    replyJumpTicket: () => { let n = 0; return { current: () => n, bump: () => { n += 1; } }; },
  });
  const row = { getAttribute: (k) => (k === "data-ids" ? "m1" : k === "data-id" ? "m1" : null), setAttribute: () => {}, removeAttribute: () => log.push("unland"), className: "", children: [], getBoundingClientRect: () => ({ top: 10, bottom: 30, left: 0 }) };
  rows.set("m1", row);
  assert.equal(owner.rowHolding("m1"), row, "the row holding the message was not found");
  assert.equal(owner.landOnAnswered("m1", "m2"), true, "the jump did not land on the row on screen");
  assert.deepStrictEqual(log, ["select:m1", "tools", "Here is the message it answers."], "the landing did not light the row and say where it is");
  assert.equal(owner.landOnAnswered("nope", "m2"), false, "a jump landed on a row that is not on screen");
  assert.equal(freshReplyArrows().countsDrawn, false, "a fresh column shared its arrows record");
});

test("`#2630 vibe-talk-reply-to-back-arrow`: a relay reply's tap lands through the one target landing, walking older pages in a long thread", async () => {
  const { createReplyArrows, freshReplyArrows } = CHANNEL_VIEW;
  const active = freshReplyArrows();
  const log = [];
  const rows = new Map();
  const landed = [];
  let moreAbove = true;
  let viewNow = "thread";
  const area = { hidden: false, children: [], scrollTop: 0, clientHeight: 100, getBoundingClientRect: () => ({ top: 0, bottom: 100, height: 100 }) };
  const owner = createReplyArrows({
    el: (id) => (id === "discord-log" ? { children: [...rows.values()] } : id === "scroll-area" ? area : { hidden: true, children: [] }),
    leftEl: () => ({ hidden: true, getBoundingClientRect: () => ({ top: 0, bottom: 0, height: 0 }) }),
    inThisColumn: (fn) => fn,
    guardQuietly: (fn) => fn,
    gatherFromReply: () => {},
    filterState: () => ({ hold: null }),
    endFilterWalk: () => {}, endSearchWalks: () => {},
    selectLanded: () => {}, setSearchOpen: () => {}, openReadRun: () => {},
    renderScrollTools: () => {}, nudge: () => {},
    setStatus: (text) => log.push(text),
    channelContextKey: () => "ctx",
    heldMessage: () => null, inView: () => true,
    selection: () => ({ view: viewNow, threadId: "t1" }),
    threading: () => true,
    olderPages: () => ({ moreAbove, cursor: moreAbove ? "c1" : null }),
    viewKey: () => viewNow,
    channelCanon: () => ({ views: new Map([["flat", {}]]) }),
    selectedChannelId: () => "C1",
    changeChannelView: async () => { viewNow = "flat"; },
    channelReadsBusy: () => false,
    loadOlder: async () => {
      moreAbove = false;
      const parent = { getAttribute: (k) => (k === "data-ids" ? "p1" : k === "data-id" ? "p1" : null), setAttribute: () => {}, removeAttribute: () => {}, className: "", children: [], getBoundingClientRect: () => ({ top: 10, bottom: 30, left: 0 }) };
      rows.set("p1", parent);
    },
    walkCursorOwed: () => false, hidingRead: () => false,
    timelineMessages: () => [], hiddenEmpty: () => false, readHiding: () => false,
    layoutColumns: () => false,
    columnSteps: () => ({ pause: () => {}, resume: () => {} }),
    activeArrows: () => active,
    replyJumpTicket: () => { let n = 0; return { current: () => n, bump: () => { n += 1; } }; },
    landOnTarget: (row, id, place) => { landed.push(id); place(row); return true; },
  });
  const reply = { getAttribute: (k) => (k === "data-reply-to" ? "p1" : k === "data-id" ? "r1" : k === "data-ids" ? "r1" : null), setAttribute: () => {}, removeAttribute: () => {}, className: "", children: [], getBoundingClientRect: () => ({ top: 10, bottom: 30, left: 0 }) };
  rows.set("r1", reply);
  await owner.jumpToAnswered(reply);
  assert.deepStrictEqual(landed, ["p1"], "the tap did not land on the answered message through the one target landing");
});

test("#1820 vibe-talk-summary-strikethrough-live: a landing moved off screen by late layout is brought back on the next frames", () => {
  const { createReplyArrows, freshReplyArrows } = CHANNEL_VIEW;
  const active = freshReplyArrows();
  const frames = [];
  const hadRaf = "requestAnimationFrame" in globalThis;
  const oldRaf = globalThis.requestAnimationFrame;
  globalThis.requestAnimationFrame = (fn) => { frames.push(fn); return frames.length; };
  try {
    const area = { hidden: false, children: [], scrollTop: 0, clientHeight: 100, getBoundingClientRect: () => ({ top: 0, bottom: 100, height: 100 }) };
    let top = 500;
    const nudges = [];
    const owner = createReplyArrows({
      el: (id) => (id === "scroll-area" ? area : { hidden: true, children: [] }),
      leftEl: () => ({ hidden: true, getBoundingClientRect: () => ({ top: 0, bottom: 0, height: 0 }) }),
      inThisColumn: (fn) => fn,
      guardQuietly: (fn) => fn,
      gatherFromReply: () => {},
      filterState: () => ({ hold: null }),
      endFilterWalk: () => {}, endSearchWalks: () => {},
      selectLanded: () => {},
      setSearchOpen: () => {}, openReadRun: () => {}, renderScrollTools: () => {},
      nudge: (_area, delta) => { nudges.push(delta); top -= delta; },
      setStatus: () => {},
      channelContextKey: () => "ctx",
      heldMessage: () => null,
      inView: () => false,
      selection: () => ({ view: "main", threadId: null }),
      threading: () => true,
      olderPages: () => ({ moreAbove: false, cursor: null }),
      viewKey: () => "main",
      channelCanon: () => ({ views: new Map() }),
      selectedChannelId: () => "C1",
      changeChannelView: async () => {},
      channelReadsBusy: () => false,
      loadOlder: () => null,
      walkCursorOwed: () => false,
      hidingRead: () => false,
      timelineMessages: () => [],
      hiddenEmpty: () => false,
      readHiding: () => false,
      layoutColumns: () => false,
      columnSteps: () => ({ pause: () => {}, resume: () => {} }),
      activeArrows: () => active,
      replyJumpTicket: () => { let n = 0; return { current: () => n, bump: () => { n += 1; } }; },
    });
    const row = {
      isConnected: true, className: "", children: [],
      getAttribute: (k) => (k === "data-id" ? "m1" : null),
      setAttribute: () => {}, removeAttribute: () => {},
      getBoundingClientRect: () => ({ top, bottom: top + 20, left: 0 }),
    };
    owner.revealRow(row);
    assert.ok(top < 100 && top + 20 > 0, `the first nudge did not land the row on screen (top=${top})`);
    // Late layout (the sheet's animated drop, content above growing)
    // shoves the landed row off screen after the landing's own turn.
    top = 500;
    while (frames.length > 0) {
      const fn = frames.shift();
      fn();
      if (top < 100 && top + 20 > 0) break;
    }
    assert.ok(top < 100 && top + 20 > 0, `late layout left the landed row off screen (top=${top}, nudges=${nudges.length})`);
    assert.ok(nudges.length >= 2, "the landing was not re-asserted after late layout moved the row");
  } finally {
    if (hadRaf) globalThis.requestAnimationFrame = oldRaf;
    else delete globalThis.requestAnimationFrame;
  }
});

test("#2261 vibe-talk-summary-link-back-race: a landing Back has ended no longer re-asserts over the place put back", () => {
  const { createReplyArrows, freshReplyArrows } = CHANNEL_VIEW;
  const frames = [];
  const hadRaf = "requestAnimationFrame" in globalThis;
  const oldRaf = globalThis.requestAnimationFrame;
  globalThis.requestAnimationFrame = (fn) => { frames.push(fn); return frames.length; };
  try {
    const make = () => {
      const active = freshReplyArrows();
      const area = { hidden: false, children: [], scrollTop: 0, clientHeight: 100, getBoundingClientRect: () => ({ top: 0, bottom: 100, height: 100 }) };
      const box = { top: 500, nudges: [], unlit: 0 };
      const owner = createReplyArrows({
        el: (id) => (id === "scroll-area" ? area : { hidden: true, children: [] }),
        leftEl: () => ({ hidden: true, getBoundingClientRect: () => ({ top: 0, bottom: 0, height: 0 }) }),
        inThisColumn: (fn) => fn,
        guardQuietly: (fn) => fn,
        gatherFromReply: () => {},
        filterState: () => ({ hold: null }),
        endFilterWalk: () => {}, endSearchWalks: () => {},
        selectLanded: () => {},
        setSearchOpen: () => {}, openReadRun: () => {}, renderScrollTools: () => {},
        nudge: (_area, delta) => { box.nudges.push(delta); box.top -= delta; },
        setStatus: () => {},
        channelContextKey: () => "ctx",
        heldMessage: () => null,
        inView: () => false,
        selection: () => ({ view: "main", threadId: null }),
        threading: () => true,
        olderPages: () => ({ moreAbove: false, cursor: null }),
        viewKey: () => "main",
        channelCanon: () => ({ views: new Map() }),
        selectedChannelId: () => "C1",
        changeChannelView: async () => {},
        channelReadsBusy: () => false,
        loadOlder: () => null,
        walkCursorOwed: () => false,
        hidingRead: () => false,
        timelineMessages: () => [],
        hiddenEmpty: () => false,
        readHiding: () => false,
        layoutColumns: () => false,
        columnSteps: () => ({ pause: () => {}, resume: () => {} }),
        activeArrows: () => active,
        replyJumpTicket: () => { let n = 0; return { current: () => n, bump: () => { n += 1; } }; },
      });
      const row = {
        isConnected: true, className: "", children: [],
        getAttribute: (k) => (k === "data-id" ? "m1" : null),
        setAttribute: () => {}, removeAttribute: (k) => { if (k === "data-landed") box.unlit += 1; },
        getBoundingClientRect: () => ({ top: box.top, bottom: box.top + 20, left: 0 }),
      };
      return { owner, row, box, active };
    };
    // The race as captured: the landing's first re-assert frame has not run when
    // Back puts the reader back (the landed row now far off screen, at 1400).
    const control = make();
    control.owner.revealRow(control.row, true);
    const landedTop = control.box.top;
    control.box.top = 1400;
    while (frames.length > 0) frames.shift()();
    assert.equal(control.box.top, landedTop, "the control did not reproduce the re-assert landing the row again over Back");
    // Fixed: Back ends the landing first, so no frame after it moves the list.
    const fixed = make();
    fixed.owner.revealRow(fixed.row, true);
    const nudgesAtLanding = fixed.box.nudges.length;
    fixed.box.top = 1400;
    fixed.owner.endLanding();
    assert.equal(fixed.active.landed, null, "the ended landing is still the column's");
    assert.equal(fixed.box.unlit, 1, "the ended landing's flash did not go out");
    let ran = 0;
    while (frames.length > 0) { frames.shift()(); ran += 1; }
    assert.ok(ran >= 1, "the landing queued no re-assert frame to check");
    assert.equal(fixed.box.nudges.length, nudgesAtLanding, `a frame after Back moved the list (nudges ${fixed.box.nudges.slice(nudgesAtLanding)})`);
    assert.equal(fixed.box.top, 1400, "the place Back put back did not hold");
    // With nothing landed, ending is a no-op.
    fixed.owner.endLanding();
    assert.equal(fixed.box.unlit, 1, "ending with nothing landed touched a row");
  } finally {
    if (hadRaf) globalThis.requestAnimationFrame = oldRaf;
    else delete globalThis.requestAnimationFrame;
  }
});

test("#2147 vibe-talk-linked-jump-centers-target: a centred landing puts the row's middle at the visible area's middle", () => {
  const { createReplyArrows, freshReplyArrows } = CHANNEL_VIEW;
  const hadWindow = "window" in globalThis;
  const oldWindow = globalThis.window;
  try {
    // Each case: the scroller's rect, the Discuss sheet's rect (or hidden), the
    // keyboard's visual height (or none), the row's height, and where the row's
    // top must land. The floating line stands at the scroller's top, so the
    // visible head is 0 + the 8px landing gap.
    const cases = [
      { name: "desktop, Discuss closed", area: { top: 0, bottom: 800, left: 0, right: 1280 }, panel: null, visual: null, height: 100, wantTop: 354 },
      { name: "phone, Discuss sheet over the foot", area: { top: 0, bottom: 915, left: 0, right: 412 }, panel: { top: 500, bottom: 915, left: 0, right: 412, height: 415 }, visual: null, height: 100, wantTop: 204 },
      { name: "desktop, Discuss panel beside the list", area: { top: 0, bottom: 800, left: 0, right: 1280 }, panel: { top: 96, bottom: 792, left: 700, right: 1272, height: 696 }, visual: null, height: 100, wantTop: 354 },
      { name: "keyboard open, viewport shrunk", area: { top: 0, bottom: 915, left: 0, right: 412 }, panel: null, visual: 579, height: 100, wantTop: 243.5 },
      { name: "taller than the visible area aligns its top", area: { top: 0, bottom: 800, left: 0, right: 1280 }, panel: null, visual: null, height: 900, wantTop: 8 },
    ];
    for (const c of cases) {
      const active = freshReplyArrows();
      let top = 2000;
      const area = { hidden: false, children: [], scrollTop: 0, clientHeight: c.area.bottom - c.area.top, getBoundingClientRect: () => ({ ...c.area, height: c.area.bottom - c.area.top, width: c.area.right - c.area.left }) };
      const panel = c.panel === null
        ? { hidden: true, children: [], getBoundingClientRect: () => ({ top: 0, bottom: 0, left: 0, right: 0, height: 0, width: 0 }) }
        : { hidden: false, children: [], getBoundingClientRect: () => ({ ...c.panel, width: c.panel.right - c.panel.left }) };
      globalThis.window = c.visual === null ? {} : { visualViewport: { height: c.visual } };
      const owner = createReplyArrows({
        el: (id) => (id === "scroll-area" ? area : id === "discuss-panel" ? panel : { hidden: true, children: [], getBoundingClientRect: () => ({ top: 0, bottom: 0, left: 0, right: 0, height: 0, width: 0 }) }),
        leftEl: () => ({ hidden: true, getBoundingClientRect: () => ({ top: 0, bottom: 0, height: 0 }) }),
        inThisColumn: (fn) => fn,
        guardQuietly: (fn) => fn,
        gatherFromReply: () => {},
        filterState: () => ({ hold: null }),
        endFilterWalk: () => {}, endSearchWalks: () => {},
        selectLanded: () => {},
        setSearchOpen: () => {}, openReadRun: () => {}, renderScrollTools: () => {},
        nudge: (_area, delta) => { top -= delta; },
        setStatus: () => {},
        channelContextKey: () => "ctx",
        heldMessage: () => null,
        inView: () => false,
        selection: () => ({ view: "main", threadId: null }),
        threading: () => true,
        olderPages: () => ({ moreAbove: false, cursor: null }),
        viewKey: () => "main",
        channelCanon: () => ({ views: new Map() }),
        selectedChannelId: () => "C1",
        changeChannelView: async () => {},
        channelReadsBusy: () => false,
        loadOlder: () => null,
        walkCursorOwed: () => false,
        hidingRead: () => false,
        timelineMessages: () => [],
        hiddenEmpty: () => false,
        readHiding: () => false,
        layoutColumns: () => false,
        columnSteps: () => ({ pause: () => {}, resume: () => {} }),
        activeArrows: () => active,
        replyJumpTicket: () => { let n = 0; return { current: () => n, bump: () => { n += 1; } }; },
      });
      const row = {
        isConnected: true, className: "", children: [],
        getAttribute: () => null,
        setAttribute: () => {}, removeAttribute: () => {},
        getBoundingClientRect: () => ({ top, bottom: top + c.height, left: 0, right: 100, height: c.height, width: 100 }),
      };
      owner.revealRow(row, true);
      assert.equal(top, c.wantTop, `${c.name}: the row's top landed at ${top}, not ${c.wantTop}`);
      // The head landing (a reply arrow's) is unchanged: top under the line.
      top = 2000;
      owner.revealRow(row);
      assert.equal(top, 8, `${c.name}: the head landing moved to ${top}`);
    }
  } finally {
    if (hadWindow) globalThis.window = oldWindow;
    else delete globalThis.window;
  }
});

test("`#624 voice-page-modularity`: replies are gathered by pointer and by thread, to any depth, and a fresh column gathers nothing", () => {
  const { createReplyGathering, freshGatherState, freshListState } = CHANNEL_VIEW;
  assert.deepStrictEqual(freshGatherState(), { gathered: null });
  assert.deepStrictEqual(freshListState(), { rowsGathered: false, outgoingKey: "", newestId: null, runRows: 0, backlog: 0 });
  const gatherRecord = freshGatherState();
  const listRecord = freshListState();
  const owner = createReplyGathering({
    el: () => ({ children: [] }),
    inThisColumn: (fn) => fn,
    threading: () => true,
    selection: () => ({ view: "flat", threadId: null }),
    channelContextKey: () => "ctx",
    knownThreadChoice: () => null,
    selectedChannelId: () => "C1",
    channelCanon: () => ({ channel: "C1", scope: null, messages: [] }),
    loadCanon: () => {},
    heldMessage: () => null,
    heldThreadRecord: (message) => (message.thread ? { id: "t1", is_root: message.thread.is_root === true } : null),
    rowMessages: () => [],
    glom: (messages) => [ [...messages] ],
    discordNode: () => ({}),
    unpackMessages: () => [], unpackHeldMessages: () => null, unpackNeedsRead: () => false,
    queueUnpackRead: () => {}, unpackFilter: () => null,
    layoutColumns: () => false, sideColumn: () => null,
    openThread: () => {}, searchOpen: () => false, setSearchOpen: () => {},
    seekMessage: async () => {}, rowHolding: () => null,
    setStatus: () => {}, renderChannelRows: () => {}, renderScrollTools: () => {},
    countOf: (n) => `${n} replies`,
    hidingRead: () => false,
    threadReplies: () => ({}),
    timelineRows: () => ({ messages: [] }),
    renderJumpNewest: () => {}, renderReplyCounts: () => {}, measureReplyArrows: () => {},
    nudge: (area, delta) => { area.scrollTop += delta; }, glideTo: (area, top) => { area.scrollTop = top; },
    cardRow: () => null, finishPackSlide: () => {}, glideBehavior: () => "auto",
    threadHue: () => "", openThreadRootId: () => null, openThreadChoice: () => null,
    rootInward: () => false, isOpenThreadRoot: () => false,
    replyArrows: () => ({ settling: null }),
    takeClaimedClick: () => false,
    drawnTop: () => 0, floatingClearance: () => 0,
    activeGather: () => gatherRecord, activeList: () => listRecord,
  });
  const messages = [
    { id: "a" },
    { id: "b", reply_to: "a" },
    { id: "c", reply_to: "b" },
    { id: "d" },
    { id: "e", thread: { id: "t1", is_root: true } },
    { id: "f", thread: { id: "t1", is_root: false } },
  ];
  assert.deepStrictEqual([...owner.repliesTo("a", messages)].sort(), ["b", "c"],
    "a reply's replies were not gathered with it");
  assert.deepStrictEqual([...owner.repliesTo("e", messages)].sort(), ["f"],
    "a thread's replies were not gathered under its root");
  assert.equal(owner.gatheredParent(), null, "a fresh column already had a gathering");
});

test("`#624 voice-page-modularity`: a new collapsed-lines count is put on between the scroll keepers, and off the main screen it is simply put on", () => {
  const { createReadingColumn } = CHANNEL_VIEW;
  const log = [];
  let screen = "settings";
  const owner = createReadingColumn({
    foldsOf: () => [],
    setFolded: () => {}, isFolded: () => true,
    collapsedLines: { current: () => 3, apply: (value) => { log.push(`apply:${value}`); return 5; } },
    savedCollapsedLines: (n) => log.push(`saved:${n}`),
    stepCollapsedLinesPreference: (d) => log.push(`step:${d}`),
    screen: () => screen,
    mainColumn: () => "main", sideColumn: () => "side",
    inColumn: (column, act) => { log.push(`in:${column}`); return act(); },
    captureScroll: () => { log.push("capture"); return "mark"; },
    restoreScroll: () => log.push("restore"),
    sideShowing: () => false,
    keepingCardPlace: (act) => { log.push("cards"); act(); },
    defaultCollapsedLines: 3,
    documentById: () => null,
  });
  assert.equal(owner.collapsedLinesChanged("5"), 5, "off the main screen the count was not put on at once");
  assert.deepStrictEqual(log, ["apply:5", "saved:5"]);
  log.length = 0;
  screen = "main";
  assert.equal(owner.collapsedLinesChanged("7"), 5);
  assert.deepStrictEqual(log, ["in:main", "capture", "cards", "apply:7", "saved:5", "in:main", "restore"],
    "on the main screen the count was not put on between the scroll keepers");
  owner.stepCollapsedLines(-1);
  assert.equal(log[log.length - 1], "step:-1", "the slider's step did not go through the preference");
});

test("`#624 voice-page-modularity`: a sent reply marks what it answers Done on the server only for another channel, and the service is not asked where its marker is wider", async () => {
  const { createSentRead } = CHANNEL_VIEW;
  const log = [];
  const owner = createSentRead({
    el: () => ({ children: [] }),
    replyColumn: () => "main", mainColumn: () => "main", sideColumn: () => "side",
    sideShowing: () => false,
    inColumn: (_c, act) => act(),
    rowHolding: () => null,
    threading: () => true,
    channelCanon: () => ({ channel: "C1", scope: null, dismissed: new Set() }),
    selectedChannelId: () => "C1",
    readHiding: () => false,
    doneArchived: () => new Set(),
    inboxLedger: () => ({ add: (...args) => { log.push(["add", ...args.slice(0, 3)]); return "kept"; }, settle: (kept) => log.push(["settle", kept]) }),
    inboxWriteOwner: () => "owner",
    queueInboxWrite: async (_stands, act) => act(),
    captureCredential: () => () => true,
    inboxPost: async (path, body) => { log.push(["post", path, body]); },
    toggleArchived: async () => { log.push(["toggle"]); },
    bookmarkAnchor: () => null,
    setStatus: (text) => log.push(["status", text]),
    doneSavingHas: () => false,
    doneSaved: async () => true,
    providerCount: () => 0,
    providerOfChannel: () => null,
    upstreamReadMark: () => true,
    heldUnansweredRoot: () => null,
    outboxValues: () => [],
    chatServiceOf: () => "chat",
    api: async (path, options) => { log.push(["api", path, options.body]); return { outcome: "scope_unknown" }; },
    readableFailure: () => "why",
    serviceReadWords: () => "words",
  });
  assert.equal(await owner.markAnsweredDone("C2", "m9"), true, "the other channel's Done was not kept");
  assert.deepStrictEqual(log, [["add", "dismiss", "C2", ["m9"]], ["post", "/api/v1/channels/C2/dismiss", { messages: ["m9"] }], ["settle", "kept"]],
    "the other channel's Done did not go through the inbox write, kept and settled");
  assert.equal(owner.serviceMarkNotAsked("thread_channel"),
    "this channel is one thread of a larger space there, and its read marker covers the whole space.");
  assert.equal(owner.serviceMarkNotAsked("marked"), null);
  const mark = await owner.markReadInService("C1", "m1", "t1");
  // `#3470 vibe-talk-system-messages`: the captured thread rides with the mark, and a
  // message in no thread names none rather than a null the server would have to guess at.
  await owner.markReadInService("C1", "m2", null);
  assert.deepStrictEqual(log.slice(-2), [
    ["api", "/api/v1/channels/C1/upstream-read", { message_id: "m1", thread_id: "t1", after_reply: true }],
    ["api", "/api/v1/channels/C1/upstream-read", { message_id: "m2", after_reply: true }]]);
  assert.deepStrictEqual(mark, { service: "chat", asked: true, marked: false, already: false,
    why: "it cannot say whether its read marker covers more than this channel." },
  "the service was asked where it cannot say what its marker covers");
});

test("`#624 voice-page-modularity`: entering a thread lands on its first unread message, opened, and a thread with nothing unread is left where it was", () => {
  const { createThreadEntry, freshEntryState } = CHANNEL_VIEW;
  assert.deepStrictEqual(freshEntryState(), { threadOwed: null, threadAwaitsRead: false, heldRead: new Set(), readOwed: null, landing: null, backGesture: null, drill: null, drillPlaced: false });
  const record = freshEntryState();
  const log = [];
  const rows = [];
  const list = { children: rows };
  const area = { scrollTop: 0, clientHeight: 100, getBoundingClientRect: () => ({ top: 0, bottom: 100 }) };
  const entry = createThreadEntry({
    el: (id) => (id === "discord-log" ? list : id === "scroll-area" ? area : { hidden: true, getBoundingClientRect: () => ({ height: 0, top: 0, bottom: 0 }) }),
    activeEntry: () => record,
    channelContextKey: () => "ctx",
    selection: () => ({ view: "thread", threadId: "t1" }),
    channelViewsHas: () => true,
    viewKey: () => "thread:t1",
    applyReadRuns: () => log.push("runs"),
    atBottom: () => false,
    renderScrollTools: () => log.push("tools"),
    requestVisibleSummaries: () => log.push("summaries"),
    floatingClearance: () => 0,
    drawnTop: (row) => row.top,
    openThreadRootId: () => null,
    isOpenThreadRoot: () => false,
    rowIsRead: (row) => row.read === true,
    rowIsUnread: (row) => row.read !== true,
    toFoot: () => log.push("foot"),
    nudge: (area, delta) => { area.scrollTop += delta; }, toPosition: (area, top) => { area.scrollTop = top; },
    setJumpNewest: (wanted) => log.push(`jump:${wanted}`),
    screen: () => "main",
    view: () => "discord",
    pinsView: () => ({ only: false }),
  });
  const read = { read: true, top: 40, hidden: false, className: "", parentNode: list, getAttribute: () => null, hasAttribute: () => false, getBoundingClientRect: () => ({ top: 40, height: 20, bottom: 60 }) };
  const unread = { read: false, top: 80, hidden: false, className: "", parentNode: list, getAttribute: (k) => (k === "data-collapsed" ? "true" : null), hasAttribute: () => false, getBoundingClientRect: () => ({ top: 80, height: 20, bottom: 100 }) };
  const after = { read: true, top: 120, hidden: false, className: "", parentNode: list, getAttribute: () => null, hasAttribute: () => false, getBoundingClientRect: () => ({ top: 120, height: 20, bottom: 140 }) };
  rows.push(read, unread, after);
  assert.equal(entry.landOnFirstUnread(), true, "the entry did not land on the first unread message");
  assert.deepStrictEqual(log, ["tools", "summaries"], "the landing was not drawn after");
  assert.equal(record.landing.first, unread, "the landing did not keep the first unread row");
  rows.length = 0;
  rows.push(read);
  assert.equal(entry.landOnFirstUnread(), false, "a thread with nothing unread was landed somewhere");
});

test("`#1818 vibe-talk-thread-drill-in-keeps-anchor`: a drill-in anchor is restored at its measured offset instead of the first-unread landing", () => {
  const { createThreadEntry, freshEntryState } = CHANNEL_VIEW;
  const record = freshEntryState();
  const log = [];
  const rows = [];
  const list = { children: rows };
  const area = { scrollTop: 0, clientHeight: 100, getBoundingClientRect: () => ({ top: 0, bottom: 100 }) };
  const entry = createThreadEntry({
    el: (id) => (id === "discord-log" ? list : id === "scroll-area" ? area : id === "channel-summary" ? { hidden: true, getBoundingClientRect: () => ({ height: 0, top: 0, bottom: 0 }) } : { hidden: true, getBoundingClientRect: () => ({ height: 0, top: 0, bottom: 0 }) }),
    activeEntry: () => record,
    channelContextKey: () => "ctx",
    selection: () => ({ view: "thread", threadId: "t1" }),
    channelViewsHas: () => true,
    viewKey: () => "thread:t1",
    applyReadRuns: () => log.push("runs"),
    atBottom: () => false,
    renderScrollTools: () => log.push("tools"),
    requestVisibleSummaries: () => log.push("summaries"),
    floatingClearance: () => 0,
    drawnTop: (row) => row.top,
    openThreadRootId: () => null,
    isOpenThreadRoot: () => false,
    rowIsRead: (row) => row.read === true,
    rowIsUnread: (row) => row.read !== true,
    toFoot: () => log.push("foot"),
    nudge: (scroller, delta) => { scroller.scrollTop += delta; }, toPosition: (scroller, top) => { scroller.scrollTop = top; },
    setJumpNewest: (wanted) => log.push(`jump:${wanted}`),
    screen: () => "main",
    view: () => "discord",
    pinsView: () => ({ only: false }),
  });
  const row = (id, top, read) => ({ read, top, hidden: false, className: "", parentNode: list,
    getAttribute: (name) => (name === "data-ids" ? id : name === "data-collapsed" ? "false" : null),
    hasAttribute: () => false, getBoundingClientRect: () => ({ top, height: 20, bottom: top + 20 }) });
  rows.push(row("m1", 10, true), row("m2", 90, true), row("m3", 130, false));
  record.threadOwed = "ctx";
  record.drill = { id: "m2", top: 40, thread: "t1" };
  entry.payThreadEntry();
  assert.equal(area.scrollTop, 50, "the anchor row was not put back at its measured offset (90 - 40)");
  assert.equal(record.threadOwed, null, "the drill-in still owed a first-unread landing");
  assert.equal(record.landing, null, "the drill-in made a first-unread landing");
  assert.deepStrictEqual(log, ["tools", "summaries"], "the anchor was not drawn after");
  // Too near the top to stay put: kept just below the floating line (0 + the 8px gap) instead.
  record.drill = { id: "m2", top: 0, thread: "t1" };
  area.scrollTop = 0;
  entry.payThreadEntry();
  assert.equal(area.scrollTop, 82, "a drill near the top was not kept just below the floating line (90 - 8)");
  // A drill owed for another thread is spent, and the entry lands as any other.
  record.drill = { id: "m2", top: 40, thread: "other" };
  record.threadOwed = "ctx";
  area.scrollTop = 0;
  log.length = 0;
  entry.payThreadEntry();
  assert.equal(record.drill, null, "a drill for another thread was kept");
});

test("`#1856 vibe-talk-read-aloud-follow-not-yanked-up`: while Read is following, the drill anchor is not re-placed", () => {
  const { createThreadEntry, freshEntryState } = CHANNEL_VIEW;
  const record = freshEntryState();
  const rows = [];
  const list = { children: rows };
  const area = { scrollTop: 500, clientHeight: 100, getBoundingClientRect: () => ({ top: 0, bottom: 100 }) };
  const entry = createThreadEntry({
    el: (id) => (id === "discord-log" ? list : id === "scroll-area" ? area : { hidden: true, getBoundingClientRect: () => ({ height: 0, top: 0, bottom: 0 }) }),
    activeEntry: () => record,
    channelContextKey: () => "ctx",
    selection: () => ({ view: "thread", threadId: "t1" }),
    channelViewsHas: () => true,
    viewKey: () => "thread:t1",
    applyReadRuns: () => {},
    atBottom: () => false,
    renderScrollTools: () => {},
    requestVisibleSummaries: () => {},
    floatingClearance: () => 0,
    drawnTop: (row) => row.top,
    openThreadRootId: () => null,
    isOpenThreadRoot: () => false,
    rowIsRead: () => true,
    rowIsUnread: () => false,
    toFoot: () => {},
    nudge: (scroller, delta) => { scroller.scrollTop += delta; }, toPosition: (scroller, top) => { scroller.scrollTop = top; },
    setJumpNewest: () => {},
    screen: () => "main",
    view: () => "discord",
    pinsView: () => ({ only: false }),
    readFollowing: () => true,
  });
  const row = (id, top) => ({ top, hidden: false, className: "", parentNode: list,
    getAttribute: (name) => (name === "data-ids" ? id : name === "data-collapsed" ? "false" : null),
    hasAttribute: () => false, getBoundingClientRect: () => ({ top, height: 20, bottom: top + 20 }) });
  rows.push(row("m1", -400), row("m2", -300));
  record.drill = { id: "m2", top: 40, thread: "t1" };
  entry.payThreadEntry();
  assert.equal(area.scrollTop, 500, "the drill anchor was re-placed over the read being followed");
});

test("`#1880 vibe-talk-no-programmatic-scroll-after-user-scroll`: the drill anchor is placed once and never re-placed after the entry settles", () => {
  const { createThreadEntry, freshEntryState } = CHANNEL_VIEW;
  const record = freshEntryState();
  const rows = [];
  const list = { children: rows };
  const area = { scrollTop: 0, clientHeight: 100, getBoundingClientRect: () => ({ top: 0, bottom: 100 }) };
  const entry = createThreadEntry({
    el: (id) => (id === "discord-log" ? list : id === "scroll-area" ? area : { hidden: true, getBoundingClientRect: () => ({ height: 0, top: 0, bottom: 0 }) }),
    activeEntry: () => record,
    channelContextKey: () => "ctx",
    selection: () => ({ view: "thread", threadId: "t1" }),
    channelViewsHas: () => true,
    viewKey: () => "thread:t1",
    applyReadRuns: () => {},
    atBottom: () => false,
    renderScrollTools: () => {},
    requestVisibleSummaries: () => {},
    floatingClearance: () => 0,
    drawnTop: (row) => row.top,
    openThreadRootId: () => null,
    isOpenThreadRoot: () => false,
    rowIsRead: () => true,
    rowIsUnread: () => false,
    toFoot: () => {},
    nudge: (scroller, delta) => { scroller.scrollTop += delta; }, toPosition: (scroller, top) => { scroller.scrollTop = top; },
    setJumpNewest: () => {},
    screen: () => "main",
    view: () => "discord",
    pinsView: () => ({ only: false }),
  });
  const row = (id, top) => ({ top, hidden: false, className: "", parentNode: list,
    getAttribute: (name) => (name === "data-ids" ? id : name === "data-collapsed" ? "false" : null),
    hasAttribute: () => false, getBoundingClientRect: () => ({ top, height: 20, bottom: top + 20 }) });
  const anchor = row("m2", 90);
  rows.push(row("m1", 10), anchor, row("m3", 130));
  record.drill = { id: "m2", top: 40, thread: "t1" };
  entry.payThreadEntry();
  assert.equal(area.scrollTop, 50, "the anchor was not placed at entry (90 - 40)");
  assert.equal(record.drillPlaced, true, "the placement was not recorded");
  // The reader has since scrolled to 500 and the rows above grew (the anchor's
  // drawn top moved): a later read landing must not re-place the anchor.
  area.scrollTop = 500;
  anchor.top = -300;
  entry.payThreadEntry();
  assert.equal(area.scrollTop, 500, "a settled drill anchor was re-placed over the reader");
});


test("`#1839 vibe-talk-composer-stays-in-view-while-dictating`: while a composer holds the view, a redraw keeps the composer, not a message", () => {
  const { createScrollKeeping } = CHANNEL_VIEW;
  const row = (id, top) => ({ id, parentNode: {}, getAttribute: () => null, getBoundingClientRect: () => ({ top, bottom: top + 40 }) });
  const rows = [row("a", 0), row("b", 40)];
  const log = { id: "discord-log", children: rows };
  const area = { scrollTop: 300, getBoundingClientRect: () => ({ top: 0, bottom: 100 }) };
  const chip = { hidden: true, getBoundingClientRect: () => ({ top: 0 }) };
  const els = { "discord-log": log, "pinned-log": { id: "pinned-log", children: [] }, "scroll-area": area, "load-older": chip, transcript: { children: [] } };
  // The composer stands in view at the foot (top 60 of a 100px band); a change that
  // moves the list moves it with the scroll position, as the drawn page's box does.
  const composer = { getBoundingClientRect: () => {
    const top = 360 - area.scrollTop;
    return { top, bottom: top + 40, height: 40 };
  } };
  let held = composer;
  const keep = createScrollKeeping({
    el: (id) => els[id], onMain: () => true, currentView: () => "discord", channelView: () => "main", pinnedOnly: () => false,
    heldFilterRow: () => null, searchWalk: () => null, atBottom: () => false,
    scrollToNewest: () => { throw new Error("the newest line was followed while dictating"); },
    renderJumpNewest: () => {}, setJumpNewest: () => {},
    composerHeld: () => held,
  });
  // A hold on a message would have scrolled the list up 300px under the box; the
  // composer hold instead leaves the list where the box stands in view.
  keep.holdingRows(() => { area.scrollTop -= 300; });
  assert.equal(area.scrollTop, 300, "the redraw moved the list off the held composer");
  held = null;
  area.scrollTop = 300;
  keep.holdingRows(() => {});
  assert.equal(area.scrollTop, 300, "with no composer held, a still list was moved");
});

test("`#2292 vibe-talk-windowed-composer-foot-fight`: the owner's composer hold, for writers outside its holds: where it stands, and one write back", () => {
  const { createScrollKeeping } = CHANNEL_VIEW;
  const log = { id: "discord-log", children: [] };
  const writes = [];
  const area = { _top: 300, getBoundingClientRect: () => ({ top: 0, bottom: 100 }) };
  Object.defineProperty(area, "scrollTop", { get() { return this._top; }, set(value) { writes.push(value - this._top); this._top = value; } });
  const els = { "discord-log": log, "pinned-log": { id: "pinned-log", children: [] }, "scroll-area": area, "load-older": { hidden: true, getBoundingClientRect: () => ({ top: 0 }) }, transcript: { children: [] } };
  // The composer's box moves with the list, standing in view at top 60 of a 100 px band.
  let offset = 360;
  const composer = { getBoundingClientRect: () => { const top = offset - area.scrollTop; return { top, bottom: top + 40, height: 40 }; } };
  let held = composer;
  const keep = createScrollKeeping({
    el: (id) => els[id], onMain: () => true, currentView: () => "discord", channelView: () => "main", pinnedOnly: () => false,
    heldFilterRow: () => null, searchWalk: () => null, atBottom: () => false,
    scrollToNewest: () => { throw new Error("the newest line was followed while the composer held the view"); },
    renderJumpNewest: () => {}, setJumpNewest: () => {},
    composerHeld: () => held,
  });
  const before = keep.heldComposerTop(area);
  assert.equal(before, 60, "the held composer's top in view was not measured");
  // A row drawn above it (a windowed re-slice, an arrival) pushes it down 25 px: one write puts it back.
  offset += 25;
  assert.equal(keep.keepComposer(area, before), true, "the composer keep did not answer for the view");
  assert.deepEqual(writes, [25], "the composer was not put back with one measured write");
  assert.equal(composer.getBoundingClientRect().top, 60, "the composer did not stand where it stood");
  // Out of the band (the reader scrolled up into the history with the box focused), or no composer: nothing to keep.
  area.scrollTop = 0;
  writes.length = 0;
  assert.equal(keep.heldComposerTop(area), null, "a composer below the band was reported as holding the view");
  held = null;
  assert.equal(keep.heldComposerTop(area), null, "with no composer held, a top was reported");
  assert.equal(keep.keepComposer(area, 60), false, "with no composer held, the keep answered for the view");
  assert.deepEqual(writes, [], "with no composer held, the list was moved");
});

test("`#1839 vibe-talk-composer-stays-in-view-while-dictating`: the drill keeper stands down while a composer holds the view", () => {
  const { createThreadEntry, freshEntryState } = CHANNEL_VIEW;
  const record = freshEntryState();
  const log = [];
  const rows = [];
  const list = { children: rows };
  const area = { scrollTop: 0, clientHeight: 100, getBoundingClientRect: () => ({ top: 0, bottom: 100 }) };
  const entry = createThreadEntry({
    el: (id) => (id === "discord-log" ? list : id === "scroll-area" ? area : { hidden: true, getBoundingClientRect: () => ({ height: 0, top: 0, bottom: 0 }) }),
    activeEntry: () => record,
    channelContextKey: () => "ctx",
    selection: () => ({ view: "thread", threadId: "t1" }),
    channelViewsHas: () => true,
    viewKey: () => "thread:t1",
    applyReadRuns: () => log.push("runs"),
    atBottom: () => false,
    renderScrollTools: () => log.push("tools"),
    requestVisibleSummaries: () => log.push("summaries"),
    floatingClearance: () => 0,
    drawnTop: (row) => row.top,
    openThreadRootId: () => null,
    isOpenThreadRoot: () => false,
    rowIsRead: (row) => row.read === true,
    rowIsUnread: (row) => row.read !== true,
    toFoot: () => log.push("foot"),
    nudge: (scroller, delta) => { scroller.scrollTop += delta; }, toPosition: (scroller, top) => { scroller.scrollTop = top; },
    setJumpNewest: (wanted) => log.push(`jump:${wanted}`),
    screen: () => "main",
    view: () => "discord",
    pinsView: () => ({ only: false }),
    composerHeld: () => true,
  });
  const row = (id, top, read) => ({ read, top, hidden: false, className: "", parentNode: list,
    getAttribute: (name) => (name === "data-ids" ? id : name === "data-collapsed" ? "false" : null),
    hasAttribute: () => false, getBoundingClientRect: () => ({ top, height: 20, bottom: top + 20 }) });
  rows.push(row("m1", 10, true), row("m2", 90, true), row("m3", 130, false));
  record.threadOwed = "ctx";
  record.drill = { id: "m2", top: 40, thread: "t1" };
  entry.payThreadEntry();
  assert.equal(area.scrollTop, 0, "the drill anchor moved the list while the composer held the view");
  assert.equal(record.threadOwed, null, "the drill-in still owed a landing while dictating");
});
test("`#1585 linked-message-always-expanded`: a thread landing opens the row it brings to the head, from the module alone", () => {
  const { createThreadEntry, freshEntryState } = CHANNEL_VIEW;
  const record = freshEntryState();
  const list = { children: [] };
  const area = { scrollTop: 0, clientHeight: 100, getBoundingClientRect: () => ({ top: 0, bottom: 100 }) };
  const entry = createThreadEntry({
    el: (id) => (id === "discord-log" ? list : id === "scroll-area" ? area : { hidden: true, getBoundingClientRect: () => ({ height: 0, top: 0, bottom: 0 }) }),
    activeEntry: () => record,
    channelContextKey: () => "ctx",
    selection: () => ({ view: "thread", threadId: "t1" }),
    channelViewsHas: () => true,
    viewKey: () => "thread:t1",
    applyReadRuns: () => {},
    atBottom: () => false,
    renderScrollTools: () => {},
    requestVisibleSummaries: () => {},
    floatingClearance: () => 0,
    drawnTop: (row) => row.top,
    openThreadRootId: () => null,
    isOpenThreadRoot: () => false,
    rowIsRead: () => true,
    rowIsUnread: () => false,
    toFoot: () => {},
    nudge: (scroller, delta) => { scroller.scrollTop += delta; }, toPosition: (scroller, top) => { scroller.scrollTop = top; },
    setJumpNewest: () => {},
    screen: () => "main",
    view: () => "discord",
    pinsView: () => ({ only: false }),
  });
  let clicks = 0;
  const head = {
    top: 40, hidden: false, className: "", parentNode: list,
    getAttribute: (name) => (name === "data-collapsed" ? "true" : null),
    hasAttribute: () => false,
    querySelector: (selector) => (selector === ".fold" ? { click: () => { clicks += 1; } } : null),
    querySelectorAll: () => [],
    getBoundingClientRect: () => ({ top: 40, height: 20, bottom: 60 }),
  };
  const first = { top: 80, hidden: false, className: "", parentNode: list, getAttribute: () => null, hasAttribute: () => false, getBoundingClientRect: () => ({ top: 80, height: 20, bottom: 100 }) };
  entry.placeEntryLanding(head, first);
  assert.equal(clicks, 1, "the head row was not opened by its own fold control");
  assert.equal(record.landing.row, head, "the landing did not keep the head row");
});

test("`#624 voice-page-modularity`: the layout button says back to the thread list out of two columns chosen from it, and a narrow window is told so", () => {
  const { createTwoColumns } = CHANNEL_VIEW;
  const log = [];
  const button = { hidden: false, title: "", attrs: {}, setAttribute(k, v) { this.attrs[k] = v; }, getClientRects: () => [{}] };
  let listLayout = false;
  let transcripts = false;
  let side = false;
  let sideUp = false;
  let major = "discord";
  let fitNow = true;
  let layoutNow = "one";
  let replyDocked = false;
  const shown = { columns: false, threadList: () => listLayout, layout: () => layoutNow, noteFit: () => false, takeListCards: () => null, takeLeftColumn: () => null, sideUp: () => sideUp, setColumns() {}, setThreadList() {}, askOneColumn() {}, takeOneColumn: () => null, whileRestoring() {}, holdListCards() {}, holdLeftColumn() {}, holdListPlace() {} };
  const choice = { picked: "two", chosen: () => choice.picked, beforeColumns: () => "list", choose: (l) => { choice.picked = l; log.push(`choose:${l}`); }, noteListBefore() {}, listBefore: () => ({ layout: "one" }), restoreBeforeColumns() {} };
  const owner = createTwoColumns({
    el: () => button, leftEl: () => button,
    layoutChoice: choice, layoutShown: shown,
    mainColumn: () => ({ name: "main" }), sideColumn: () => ({ name: "side", mode: "list" }),
    activeColumn: () => ({ name: "main" }), columnSide: () => side,
    useColumn: () => {}, inColumn: (_c, act) => act(),
    screen: () => "main", view: () => major, transcriptsOpen: () => transcripts, columnsFitNow: () => fitNow, threading: () => true,
    selectedChannelId: () => "C1",
    selection: () => ({ view: "main", threadId: null, thread: null, origin: null }),
    channelCanon: () => ({ channel: "C1", scope: null, threads: [] }),
    settleFocus: () => log.push("focus"), setStatus: (t) => log.push(t),
    noteDeepLinkReaderMove: () => {}, guardQuietly: (fn) => fn,
    renderThreadSelect: () => {}, scheduleColumnLinks: () => {}, scheduleBackSync: () => {},
    cardAnchor: () => null, renderSideCards: () => {},
    readerPlace: () => ({ pinned: true, seen: [] }), keepReaderPlace: () => true,
    changeChannelView: () => {}, viewOnScreen: () => null,
    rememberView: () => {}, settleUiState: () => {}, saveUiState: () => {},
    configApplied: () => true, hydrateChannelScope: () => {}, restoreChannelComposer: () => {},
    selectSideThread: () => {}, showSideList: () => log.push("cards"),
    renderSearchInAll: () => {}, refreshSearchCount: () => {},
    closeReply: () => {}, replyState: () => ({ docked: replyDocked, target: null, pending: null, focusTaken: false }),
    nodeWithin: () => false, focusLost: () => false,
    endSearchWalk: () => {}, endRepliesWalk: () => {},
    dropReplyArrowTap: () => {}, putRepliesBack: () => {},
    rememberChannelDraft: () => {}, rememberChannelContext: () => {},
    reopenPendingReply: () => true, holdingPendingReply: (act) => act(), renderMainToggle: () => {}, renderOrderToggle: () => {},
    placeMainCard: () => {}, renderUnpackToggle: () => {}, renderRepliesSearch: () => {},
    noteLinkedSelection: () => {}, closeOverscroll: () => {}, renderSideFreshness: () => {},
    setTextIfChanged: () => {}, nameSideRegion: () => {},
    paintThreadCard: () => {}, replyTally: () => null,
    knownThreadChoice: () => null, openThreadChoice: () => null,
    threadName: () => "thread", threadStillKnown: () => false,
    defaultChannelView: () => "main",
    openingChannelView: () => ({ view: "main", thread: null, summary: null, origin: null }),
    followIfPinned: () => {}, scrollToNewest: () => {},
    pinsView: () => ({ only: false }),
    leaveThreadList: () => {},
    catchUpHeldView: () => false, readFilterKeeps: () => () => true,
    settleAfterRead: () => {}, timelineRows: () => ({ messages: [] }),
    hiddenEmpty: () => false, hidingRead: () => false,
    channelReadPosition: () => ({}), syncUnreadReplies: () => {},
    placeCardAnchor: () => true, cardsPlacedUnderLists: () => {},
    sameCardPlace: () => false, liveFollowersMain: () => false,
    transcriptPlacePostCard: () => {}, transcriptCardShown: () => false,
    reopenedViewsIncludes: () => false, channelOnScreen: () => true,
  });
  owner.renderColumnToggle();
  assert.equal(button.attrs["aria-pressed"], "true", "two columns chosen from the list was not pressed on the button");
  assert.equal(button.title, "Back to the thread list");
  assert.equal(owner.columnsOffered(), true);
  assert.equal(owner.COLUMNS_TOO_NARROW, "Two columns need a wider window; they come back when it is wider.");
  // `#3359`: the layout and the sight of it part company only under Transcripts, which is
  // what lets drawing and history keep the list while the keys can't reach it.
  listLayout = true;
  assert.deepStrictEqual([owner.threadListOnScreen(), owner.threadListInSight()], [true, true]);
  transcripts = true;
  assert.deepStrictEqual([owner.threadListOnScreen(), owner.threadListInSight()], [true, false],
    "Transcripts took the list's layout away, or left its cards in sight");
  listLayout = false;
  assert.deepStrictEqual([owner.threadListOnScreen(), owner.threadListInSight()], [false, false]);
  // `#3359`: the channel's sight is by column. Transcripts covers the left one and the list
  // it stands over, while the right column beside it is the reader's; a right column that
  // isn't drawn, and any other major view, have no channel in sight at all.
  assert.equal(owner.channelInSight(), false, "the left channel was in sight under Transcripts");
  side = true;
  assert.equal(owner.channelInSight(), false, "a right column that isn't drawn was in sight");
  sideUp = true;
  assert.equal(owner.channelInSight(), true, "two columns lost the right channel beside Transcripts");
  listLayout = true;
  assert.equal(owner.channelInSight(), false, "the covered cards were in sight");
  transcripts = false;
  assert.equal(owner.channelInSight(), true, "the thread list in sight had no channel");
  side = false;
  assert.equal(owner.channelInSight(), false, "Main behind the thread list was in sight");
  listLayout = false;
  assert.equal(owner.channelInSight(), true);
  major = "voice";
  assert.equal(owner.channelInSight(), false, "the call's view offered the channel's keys");
  assert.equal(owner.channelInSightOnReturn(), false);
  // `#3359`: the return is judged by the window now, not the layout up.
  // Two columns chosen from the list stand here, with Transcripts over the
  // left: wide, the right column comes back beside it; narrow, two columns
  // wait as the covered list and nothing is in sight in either column.
  major = "discord";
  transcripts = true;
  fitNow = true;
  side = true;
  assert.equal(owner.channelInSightOnReturn(), true, "a wider window didn't bring the right column back on return");
  side = false;
  assert.equal(owner.channelInSightOnReturn(), false, "Transcripts left the left channel in sight on return");
  fitNow = false;
  side = true;
  assert.equal(owner.channelInSightOnReturn(), false, "a narrower window kept a right column it can't draw");
  transcripts = false;
  assert.equal(owner.channelInSightOnReturn(), true, "the list two columns wait as wasn't in sight on return");
  side = false;
  assert.equal(owner.channelInSightOnReturn(), false, "Main behind that list was in sight on return");
  // `#3359`: a reply the return still covers, judged by that same
  // layout and by the one up now. Narrow, two columns wait as the
  // covered list and a reply already among its cards stays covered;
  // widened, the cards come back beside Transcripts. Two columns up
  // now are never the case, however narrow it has become, since
  // leaving them puts the reply away pending, and no pending reply
  // reopens while no channel is in sight.
  transcripts = true;
  assert.equal(owner.replyCoveredOnReturn(), false, "no reply was covered on return");
  replyDocked = true;
  layoutNow = "list";
  fitNow = false;
  assert.equal(owner.replyCoveredOnReturn(), true, "a reply among the covered cards wasn't covered on return");
  fitNow = true;
  assert.equal(owner.replyCoveredOnReturn(), false, "a wider window didn't bring the covered reply back");
  fitNow = false;
  layoutNow = "two";
  assert.equal(owner.replyCoveredOnReturn(), false,
    "two columns narrowed beside a day refused the box their hand-off leaves");
  layoutNow = "one";
  assert.equal(owner.replyCoveredOnReturn(), true, "a reply the return covers from one column wasn't covered");
  transcripts = false;
  assert.equal(owner.replyCoveredOnReturn(), false, "the thread list in sight covered its reply");
  transcripts = true;
  major = "docs";
  assert.equal(owner.replyCoveredOnReturn(), false, "Documents answered for the channel's reply");
});

test("`#624 voice-page-modularity`: a card says its thread's replies and unread by the tally it is handed, and a fresh pass draws nothing twice", () => {
  const { createSideCards } = CHANNEL_VIEW;
  const owner = createSideCards({
    leftEl: () => ({ children: [], getAttribute: () => null, setAttribute: () => {} }),
    cardView: (choice) => ({ text: `words of ${choice.id}`, mode: "card", cut: null }),
    messageText: (m) => m.content,
    stillToDo: () => false,
    channelCanon: () => ({ channel: "C1", dismissed: new Set() }),
    sideColumn: () => ({}),
    inColumn: (_c, act) => act(),
    unseenReplies: () => 0,
    // `#2632`: the one fold over the tally handed in, as the page wires it.
    threadUnread: (id, _root, handed) => {
      const entry = handed.threads.get(id);
      return { unread: entry ? entry.unread : 0, unseen: 0, serverExact: null };
    },
    repliesPartlyHeld: () => false,
    exactReplyCount: () => 2,
    pendingInto: () => 0,
    threadCount: (count, exact) => exact === false ? `about ${count} replies` : `${count} replies`,
    unpackHeldMessages: () => [],
    unpackSignature: () => "", unpackReadSignature: () => "", unpackFilter: () => null,
    foldedOneIds: () => [],
    viewKey: () => "thread:t1",
    threadChoices: () => [],
    inThreadOrder: (choices) => [...choices],
    cardOrderOnScreen: () => "latest",
    watchPendingSummaries: () => {},
    cardIsSummarized: () => false,
    briefAge: () => "1h",
    threadName: (choice) => `name ${choice.id}`,
    unpackWatch: () => ({ unwatch: () => {}, stop: () => {} }),
    dressChannelRow: () => {}, answeredBy: () => null,
    replyTally: () => ({ threads: new Map() }),
    readMode: () => "show", readRunsSuspended: () => false,
    cardPackingMode: () => "", combineOn: () => false,
    nowPlaying: () => null, pendingRead: () => null, markReadingCard: () => {},
    mainRowsOnScreen: () => false, mainRowMessages: () => [],
    messageLook: () => "", readLook: () => "",
    olderThreadsToRead: () => false, keepingCardPlace: (act) => act(),
    sideCard: () => ({}), countSideCard: () => {}, paintLitCard: () => {},
    unpackBlock: () => [], redrawUnpackBlock: () => {},
    doneArchived: () => new Set(), setDoneArchived: () => {}, caughtUpDone: (held) => held,
    mainRunsAmong: () => [], mainRows: () => [],
    foldCardRuns: () => {}, filterSideCards: () => {},
    cardsCycle: () => false, sideCardsShown: () => false,
    outboxValues: () => [], eachColumn: () => {}, renderOutgoingMessages: () => {},
    replyState: () => ({ docked: false, pending: null }),
    placeInlineReply: () => {}, reopenPendingReply: () => {},
    setTextIfChanged: () => {}, threadPagesLoading: () => false,
    selectedChannelId: () => "C1", cardState: () => "whole",
  });
  const tally = { threads: new Map([["t1", { unread: 3, held: 2 }]]) };
  const choice = { id: "t1", count: 5, root: { id: "r1", content: "first line\nsecond line" } };
  assert.equal(owner.sideCardUnread(choice, tally), "3 unread");
  assert.equal(owner.sideCardReplies(choice, tally), "5 replies", "the card did not say the count it was handed");
  assert.deepStrictEqual(owner.cardMessageCount(choice, tally), { messages: 6, exact: true });
  assert.equal(owner.cardLines({ content: "a  b\n\nc" }), "a b\nc", "a card's lines were not folded as its root's are");
  assert.equal(owner.threadIsRead(choice, ""), true);
});

test("`#624 voice-page-modularity`: a filter change keeps the reader's message where it is, and the reader's own act lets it go", () => {
  const { createFilterPlace, freshFilterState } = CHANNEL_VIEW;
  assert.deepStrictEqual(freshFilterState(), { hold: null });
  const record = freshFilterState();
  const log = [];
  const area = { scrollTop: 100 };
  const row = { parentNode: null, className: "", getAttribute: () => null, hasAttribute: () => false, getBoundingClientRect: () => ({ top: 140 }) };
  const list = { children: [row] };
  row.parentNode = list;
  const owner = createFilterPlace({
    el: () => area,
    activeFilter: () => record,
    activeColumn: () => "main",
    columnSide: () => false,
    mainColumn: () => "main", sideColumn: () => "side",
    inColumn: (_c, act) => act(),
    eachColumn: (act) => act(),
    screen: () => "main", view: () => "discord",
    renderOlderControl: () => {}, dismissStatus: () => {},
    filterPlace: () => "main",
    pinsView: () => ({ only: false }),
    visibleList: () => list,
    listEmptied: () => false,
    atBottom: () => false,
    quickReplyHolds: () => false,
    endSearchWalks: () => {},
    scrollToNewest: () => log.push("newest"),
    nudge: (area, delta) => { area.scrollTop += delta; }, toPosition: (area, top) => { area.scrollTop = top; },
    renderJumpNewest: () => log.push("jump"),
    guardQuietly: (fn) => fn,
    setStatus: (text) => log.push(text),
    sidePane: () => ({ marks: new Map(), context: () => "main", head: () => 0, foot: () => 0 }),
    channelPane: () => ({ marks: new Map(), context: () => "main", head: () => 0, foot: () => 0 }),
    markOf: () => null, markedRow: () => null, rowInView: () => false,
    takeRow: () => {}, rowOf: (_p, r) => r, paneRows: () => [],
    releaseRow: () => {}, rowTimeTabStop: () => {}, drawSelection: () => {},
    hidingRead: () => false, threading: () => true,
    timelineRows: () => ({ messages: [] }),
    olderPages: () => ({ moreAbove: false, cursor: null }),
    loadOlder: () => null, walkCursorOwed: () => false,
    channelContextKey: () => "ctx",
    scrollAnchor: () => null,
    listPlaceTop: () => 100,
    floatingClearance: () => 0,
    messageTop: () => 150,
    rowMessages: () => [],
    clearEntryLanding: () => log.push("entry-spent"),
    sideShowing: () => false,
  });
  record.hold = { key: JSON.stringify(["main", false]), row, ids: ["m1"], offset: 40, at: 100, origin: { newest: false, row, ids: ["m1"], selected: null, drawn: false, focused: false, time: 1, offset: 40, alternate: null }, mark: null };
  assert.equal(owner.heldFilterRow(), row, "the held row was not the one the change kept");
  owner.readerActed();
  assert.equal(record.hold, null, "the reader's own act did not let the hold go");
  assert.equal(freshFilterState().hold, null, "a fresh column shared its filter hold");
});

test("`#2262 vibe-talk-search-head-room-two-columns`: a reader at the head of a list that fits keeps the head row through the search, not the newest line", () => {
  const { createFilterPlace, freshFilterState } = CHANNEL_VIEW;
  // The list fits: the reader at scrollTop 0 is at its head and at its newest line at once.
  const run = ({ typed, side = false, scrollTop = 0 }) => {
    const record = freshFilterState();
    const log = [];
    const area = { scrollTop };
    let room = 0;
    const row = {
      parentNode: null, className: "", hidden: false,
      getAttribute: (name) => (name === "data-search" ? "" : name === "data-ids" ? "m1" : null),
      hasAttribute: () => false,
      getBoundingClientRect: () => ({ top: 140 + room - area.scrollTop, bottom: 200 + room - area.scrollTop }),
    };
    const list = { children: [row] };
    row.parentNode = list;
    const pane = { marks: new Map(), context: () => "main", head: () => 100, foot: () => 800 };
    const owner = createFilterPlace({
      el: () => area,
      activeFilter: () => record,
      activeColumn: () => "main",
      columnSide: () => side,
      searchWordsTyped: () => typed,
      mainColumn: () => "main", sideColumn: () => "side",
      inColumn: (_c, act) => act(),
      eachColumn: (act) => act(),
      screen: () => "main", view: () => "discord",
      renderOlderControl: () => {}, dismissStatus: () => {},
      filterPlace: () => "main",
      pinsView: () => ({ only: false }),
      visibleList: () => list,
      listEmptied: () => false,
      atBottom: () => true,
      quickReplyHolds: () => false,
      endSearchWalks: () => {},
      scrollToNewest: () => log.push("newest"),
      nudge: (target, delta) => { target.scrollTop += delta; }, toPosition: (target, top) => { target.scrollTop = top; },
      renderJumpNewest: () => {},
      guardQuietly: (fn) => fn,
      setStatus: (text) => log.push(text),
      sidePane: () => pane, channelPane: () => pane,
      markOf: () => null, markedRow: () => null, rowInView: () => false,
      takeRow: () => {}, rowOf: (_p, r) => r, paneRows: () => [],
      releaseRow: () => {}, rowTimeTabStop: () => {}, drawSelection: () => {},
      hidingRead: () => false, threading: () => true,
      timelineRows: () => ({ messages: [] }),
      olderPages: () => ({ moreAbove: false, cursor: null }),
      loadOlder: () => null, walkCursorOwed: () => false,
      channelContextKey: () => "ctx",
      scrollAnchor: () => null,
      listPlaceTop: () => 100,
      floatingClearance: () => 100,
      messageTop: (placed) => placed.getBoundingClientRect().top,
      rowMessages: () => [],
      clearEntryLanding: () => {},
      sideShowing: () => false,
    });
    const before = row.getBoundingClientRect().top;
    const anchor = owner.filterAnchor();
    // The key's change: the chip panel's room comes in above the rows.
    owner.keepingFilterPlace(() => { room = 59; });
    return { anchor, log, moved: row.getBoundingClientRect().top - before, scrollTop: area.scrollTop };
  };
  const head = run({ typed: true });
  assert.equal(head.anchor.newest, false, "a reader at the head of a list that fits was taken for a newest-line reader");
  assert.deepStrictEqual(head.log, [], "the search followed the newest line for a reader at the head of a list that fits");
  assert.equal(head.moved, 0, "the head row moved across the search's change");
  assert.equal(head.scrollTop, 59, "the head row was not kept by the scroll");
  // Everything else at the newest line follows it, as before: no words in the search, the right
  // column's own list, or a reader scrolled even a little into the list.
  for (const [why, args] of [["no words in the search", { typed: false }], ["the right column", { typed: true, side: true }],
    ["a reader scrolled into the list", { typed: true, scrollTop: 5 }]]) {
    const other = run(args);
    assert.equal(other.anchor.newest, true, `${why}: the newest line was not the anchor`);
    assert.deepStrictEqual(other.log, ["newest"], `${why}: the change did not follow the newest line`);
  }
});

test("`#2557 filter-walk-past-far-cards`: while a far search card stands, a filter change never reads the plain older page", async () => {
  const { createFilterPlace, freshFilterState } = CHANNEL_VIEW;
  const run = async (farCard) => {
    const record = freshFilterState();
    const calls = [];
    const area = { scrollTop: 100 };
    const mkRow = (id, top, { card = false, hidden = false } = {}) => ({
      parentNode: null, className: "", hidden,
      getAttribute: (name) => (name === "data-search" ? "" : name === "data-ids" ? id : card && name === "data-server-hit" ? "card" : null),
      hasAttribute: (name) => card && name === "data-server-hit",
      getBoundingClientRect: () => ({ top, bottom: top + 50 }),
    });
    const keptCard = mkRow("720", 140, { card: true, hidden: true });
    const shownCard = mkRow("730", 200, { card: true });
    const loadedRow = mkRow("800", 260);
    const list = { children: farCard ? [keptCard, shownCard, loadedRow] : [loadedRow] };
    for (const row of list.children) row.parentNode = list;
    const pane = { marks: new Map(), context: () => "main", head: () => 0, foot: () => 800 };
    const owner = createFilterPlace({
      el: (id) => (id === "discord-log" ? list : area),
      activeFilter: () => record, activeColumn: () => "main", columnSide: () => false,
      mainColumn: () => "main", sideColumn: () => "side",
      inColumn: (_c, act) => act(), eachColumn: (act) => act(),
      screen: () => "main", view: () => "discord",
      renderOlderControl: () => {}, dismissStatus: () => {},
      filterPlace: () => "main", pinsView: () => ({ only: false }),
      visibleList: () => list, listEmptied: () => false,
      atBottom: () => false, quickReplyHolds: () => false, endSearchWalks: () => {},
      scrollToNewest: () => calls.push("newest"),
      nudge: (target, delta) => { target.scrollTop += delta; }, toPosition: (target, top) => { target.scrollTop = top; },
      renderJumpNewest: () => {}, guardQuietly: (fn) => fn,
      setStatus: (text) => calls.push(text),
      sidePane: () => pane, channelPane: () => pane,
      markOf: () => null, markedRow: () => null, rowInView: () => false,
      takeRow: () => {}, rowOf: (_p, r) => r, paneRows: () => [], releaseRow: () => {},
      rowTimeTabStop: () => {}, drawSelection: () => {},
      hidingRead: () => false, threading: () => true,
      timelineRows: () => ({ messages: [{ id: "800", timestamp: 8000 }] }),
      olderPages: () => ({ moreAbove: true, cursor: "c:550" }),
      loadOlder: () => { calls.push("older"); return Promise.resolve(); },
      walkCursorOwed: () => false, channelContextKey: () => "ctx", scrollAnchor: () => null,
      listPlaceTop: () => 100, floatingClearance: () => 0,
      messageTop: (row) => row.getBoundingClientRect().top,
      rowMessages: (row) => [{ id: row.getAttribute("data-ids"), timestamp: Number(row.getAttribute("data-ids")) * 10 }],
      clearEntryLanding: () => {}, sideShowing: () => false,
    });
    const anchor = { newest: false, row: keptCard, ids: ["720"], selected: "720", drawn: false, focused: false, time: 7200, offset: 40, alternate: null };
    owner.placeFilterAnchor(anchor);
    await new Promise((resolve) => setTimeout(resolve, 0));
    return { calls, hold: record.hold };
  };
  const withCard = await run(true);
  assert.ok(!withCard.calls.includes("older"), `while a far card stands the filter walk read the plain older page: ${withCard.calls}`);
  assert.ok(withCard.hold && withCard.hold.ids.includes("730"), "the reader was not placed on the nearest shown far card");
  const withoutCard = await run(false);
  assert.ok(withoutCard.calls.includes("older"), "without far cards the filter walk no longer reads older pages");
});

test("`#624 voice-page-modularity`: the relay mode is read, drawn and switched from the module alone", () => {
  const { createLiveState } = CHANNEL_VIEW;
  const stored = new Map();
  const status = [];
  const calls = [];
  const els = new Map();
  const el = (id) => {
    if (!els.has(id)) els.set(id, { attrs: new Map(), textContent: "", title: "", value: "",
      setAttribute(name, value) { this.attrs.set(name, String(value)); } });
    return els.get(id);
  };
  const owner = createLiveState({
    deviceStorage: () => ({ getItem: (k) => stored.get(k) ?? null, setItem: (k, v) => stored.set(k, v) }),
    el,
    setStatus: (text) => status.push(text),
    renderChannelFreshness: () => calls.push("fresh"),
    connectionLive: () => calls.push("live"),
    liveFollow: { start: (id, from) => calls.push(["start", id, from]), stop: () => calls.push("stop") },
  });
  assert.equal(owner.relayMode(), "gist", "an absent choice did not fall through to the default");
  stored.set(owner.RELAY_KEY, "off");
  assert.equal(owner.relayMode(), "off", "an old off did not stay off");
  stored.set(owner.RELAY_KEY, "on");
  assert.equal(owner.relayMode(), "gist", "an old on did not fall through to summarizing");
  owner.chooseReadNew("full");
  assert.equal(stored.get(owner.RELAY_KEY), "full");
  assert.equal(el("read-new").attrs.get("data-mode"), "full");
  assert.equal(el("read-new-label").textContent, "Full");
  assert.equal(el("relay-to-agent").value, "full");
  assert.deepStrictEqual(status, ["New messages: read out in full during a call"]);
  owner.renderLiveState();
  owner.startChannelStream("c1");
  owner.stopChannelStream();
  assert.deepStrictEqual(calls, ["fresh", "live", ["start", "c1", null], "stop"]);
});

test("`#624 voice-page-modularity`: Done's state, saving wait and refused-write settle, from the module alone", async () => {
  const { createDoneAct, freshDoneState } = CHANNEL_VIEW;
  const a = freshDoneState(); const b = freshDoneState();
  a.archived.add("m1");
  assert.equal(b.archived.size, 0, "a fresh column shared its Done set");
  let timer = 0;
  const clock = { setTimeout: () => ++timer, clearTimeout: () => {}, now: () => 0 };
  const noop = () => {};
  const owner = createDoneAct({
    api: async () => ({}), clockOnUse: () => clock, dismissStatus: noop, doneHeldHere: () => false,
    doneSettlesHere: () => null, el: () => ({ children: [], hidden: false }),
    followDoneEverywhere: noop, guardQuietly: (fn) => fn, heldDonePart: (h) => h,
    hidingRead: () => false, holdingMessage: (fn) => fn(), holdingReplyArrows: (fn) => fn(),
    idsOf: () => [], inColumn: (_c, fn) => fn(), inOtherColumn: (fn) => fn(),
    listState: () => ({ backlog: 0, rowsGathered: false }), listedMessages: () => [],
    loadTodo: async () => {}, markHeldDone: () => null, messageText: () => "", nextUndoAt: () => 0,
    pinsView: () => ({ only: false }), readSpeaksFor: () => true, refreshAfterLiveMutation: noop,
    renderCachedTimeline: noop, renderChannelRows: noop, renderChannelSeam: noop,
    renderReadModeControl: noop, renderReplyLinks: noop, renderScrollTools: noop, renderSideColumn: noop,
    retryingWrite: (fn) => fn(), rowMessages: () => [], saveChannelScope: noop,
    selectedChannelId: () => "c1", selection: () => ({ view: "flat" }), sendBookmark: noop,
    setStatus: noop, settleHeldDone: noop, singleDoneBump: () => null, stageBookmark: () => null,
    statusSays: () => false, syncUnreadReplies: noop, threadForMessageId: () => null,
    timeOf: () => 0, todoSummary: () => null, token: () => "t", tokenFingerprint: () => "f",
    undoLabel: () => "Undo", undoName: () => "", voiceTranscript: () => ({ CLEAR_ARMED_MS: 100 }),
    writeInBatches: async () => [], channelStore: () => ({ current: () => ({ channel: "c1", dismissed: new Set() }) }),
    providerFacts: { threading: () => false },
    columnWork: () => ({ active: () => ({ done: a }), side: () => false }),
    columns: () => ({ side: { mode: "thread" } }),
    readModes: () => ({ hiding: () => false, mode: () => "show" }),
    readLedger: () => ({ writtenIds: () => [], forget: noop }),
    captureCredential: () => () => true,
    lastDismissal: () => ({ current: () => null, set: noop }),
    inboxLedger: () => ({ add: () => 1, settle: noop, beat: noop, takeLeftOver: () => [] }),
  });
  assert.equal(owner.doneState(), a, "doneState was not the column's own record");
  owner.noteArchived({ dismissed: ["m2"] }, false);
  assert.deepStrictEqual([...a.archived].sort(), ["m1", "m2"]);
  // `#3216 vibe-talk-archive-comes-back`: a replacing page speaks only for the
  // messages it carries. A thread list carries none and Main's page carries no
  // replies, so neither may forget an archive the column holds for another row.
  owner.noteArchived({ messages: [], dismissed: [] }, true);
  assert.deepStrictEqual([...a.archived].sort(), ["m1", "m2"],
    "a page carrying no messages forgot the column's archives");
  owner.noteArchived({ messages: [{ id: "m1" }], dismissed: [] }, true);
  assert.deepStrictEqual([...a.archived], ["m2"],
    "a page did not settle a message it carries, or settled one it does not");
  const settle = owner.noteDoneSaving(["m2"]);
  let answered = null;
  const waiting = owner.doneSaved(["m2"]).then((v) => { answered = v; });
  await Promise.resolve();
  assert.equal(answered, null, "doneSaved answered before the write settled");
  settle();
  await waiting;
  assert.equal(answered, true, "doneSaved did not answer Done once settled");
  owner.noteInboxWrite(["m3"]); owner.noteInboxWrite(["m3"]);
  const stands = owner.settleInboxWrite(["m3"], true, new Set());
  assert.deepStrictEqual([...stands], ["m3"], "a refused write with a later one on its way took the act back");
});

test("#1820 vibe-talk-summary-strikethrough-live: Done, put back and landed read state notify the read set's watchers at once", async () => {
  const { createDoneAct, freshDoneState } = CHANNEL_VIEW;
  const state = freshDoneState();
  let notices = 0;
  const clock = { setTimeout: () => 1, clearTimeout: () => {}, now: () => 0 };
  const noop = () => {};
  const owner = createDoneAct({
    api: async () => ({}), clockOnUse: () => clock, dismissStatus: noop, doneHeldHere: () => false,
    doneSettlesHere: () => null,
    el: () => ({ children: [], hidden: false, textContent: "", setAttribute: () => {}, removeAttribute: () => {}, replaceChildren: () => {} }),
    followDoneEverywhere: noop, guardQuietly: (fn) => fn, heldDonePart: (h) => h,
    hidingRead: () => false, holdingMessage: (fn) => fn(), holdingReplyArrows: (fn) => fn(),
    idsOf: () => [], inColumn: (_c, fn) => fn(), inOtherColumn: (fn) => fn(),
    listState: () => ({ backlog: 0, rowsGathered: false }),
    listedMessages: () => [{ id: "m1" }],
    markHeldDone: () => null, messageText: () => "", nextUndoAt: () => 0,
    pinsView: () => ({ only: false }), readSpeaksFor: () => true, refreshAfterLiveMutation: noop,
    renderCachedTimeline: noop, renderChannelRows: noop, renderChannelSeam: noop,
    renderReadModeControl: noop, renderReplyLinks: noop, renderScrollTools: noop, renderSideColumn: noop,
    retryingWrite: (fn) => fn(), rowMessages: () => [], saveChannelScope: noop,
    selectedChannelId: () => "c1", selection: () => ({ view: "flat" }), sendBookmark: noop,
    setStatus: noop, settleHeldDone: noop, singleDoneBump: () => null, stageBookmark: () => null,
    statusSays: () => false, syncUnreadReplies: noop, threadForMessageId: () => null,
    timeOf: () => 0, token: () => "t", tokenFingerprint: () => "f",
    undoLabel: () => "Undo", undoName: () => "", voiceTranscript: () => ({ CLEAR_ARMED_MS: 100 }),
    writeInBatches: async (route, ids) => [...ids], channelStore: () => ({ current: () => ({ channel: "c1", dismissed: new Set() }) }),
    providerFacts: { threading: () => false },
    columnWork: () => ({ active: () => ({ done: state }), side: () => false }),
    columns: () => ({ side: { mode: "thread" } }),
    readModes: () => ({ hiding: () => false, mode: () => "show" }),
    readLedger: () => ({ writtenIds: () => [], forget: noop }),
    captureCredential: () => () => true,
    lastDismissal: () => ({ current: () => null, set: noop }),
    inboxLedger: () => ({ add: () => 1, settle: noop, beat: noop, takeLeftOver: () => [] }),
    onReadStateChanged: () => { notices += 1; },
  });
  await owner.dismissMessages({ messages: ["m1"] });
  assert.equal(state.archived.has("m1"), true, "the Done did not take");
  assert.ok(notices >= 1, "a Done from the row did not notify the read set's watchers at once");
  const afterDone = notices;
  await owner.restoreMessages(["m1"]);
  assert.equal(state.archived.has("m1"), false, "the put back did not take");
  assert.ok(notices > afterDone, "a put back from the row did not notify the read set's watchers at once");
  const afterBack = notices;
  owner.noteArchived({ dismissed: ["m1"] }, false);
  assert.equal(state.archived.has("m1"), true, "landed read state did not take");
  assert.ok(notices > afterBack, "read state landing with a read did not notify the read set's watchers");
});

test("`#624 voice-page-modularity`: a thread's count comes from its summary before its own record, and Main is inherited from All's cover", () => {
  const { createChannelViews } = CHANNEL_VIEW;
  const canon = {
    channel: "C1",
    threads: [{ id: "t1", reply_count: 4, reply_count_exact: false, root: { id: "r1" } }],
    messages: [],
    views: new Map([["flat", { live: true, at: 10, notice: "note", cursor: "c", newest: "n", fullAt: 1 }]]),
    dismissed: new Set(),
  };
  const owner = createChannelViews({
    el: () => ({ hidden: false, children: [], setAttribute: () => {}, replaceChildren: () => {} }),
    leftEl: () => ({ hidden: false }),
    columnSide: () => false,
    channelCanon: () => canon,
    view: () => "discord",
    threading: () => true,
    entryState: () => ({ threadOwed: null, threadAwaitsRead: false, heldRead: new Set(), readOwed: null, landing: null, backGesture: null, drill: null, drillPlaced: false }),
    selection: () => ({ view: "main", threadId: null, thread: null, origin: null }),
    readMode: () => "show",
    transcriptShown: () => false,
    selectedChannelId: () => "C1",
    heldMessage: () => null,
    providerOfChannel: () => null,
    providersSize: () => 0,
    repliesInThreadCapability: () => false,
    threadOf: (m) => (m && m.thread ? String(m.thread.id) : null),
    rowMessages: () => [],
    renderSideColumn: () => {}, renderThreadSelect: () => {}, renderThreadHeading: () => {},
    followReplyStore: () => {}, markListView: () => {}, paintAllThreadFocus: () => {},
    pinsView: () => ({ only: false }),
    renderOutgoingMessages: () => {}, syncCanonDismissed: () => {},
    timelineRows: () => ({ messages: [], threads: [] }),
    olderPages: () => ({ moreAbove: false, cursor: null }),
    captureScroll: () => null,
    loadState: () => ({ freshAt: 0, freshness: "fresh", generation: 0 }),
    doneState: () => ({ archived: new Set() }),
    idsOf: () => [], shownRowFor: () => null, atBottom: () => true,
    noteDeepLinkReaderMove: () => {}, putDockedReplyAway: () => {},
    replyDocked: () => false, replyColumn: () => null, activeColumn: () => null,
    putRepliesBack: () => {}, dropReplyArrowTap: () => {}, rememberChannelDraft: () => {},
    setPinnedOnly: () => {}, viewOnScreen: () => null, saveUiState: () => {},
    scheduleBackSync: () => {}, voiceCall: () => ({ renderControls: () => {} }),
    threadOutrunsStore: () => false, heldViewRows: () => [],
    drawProjection: () => false, drawHeldRows: () => false,
    setChannelFreshness: () => {}, saveChannelScope: () => {},
    walkCursorOwed: () => false, maybeLoadOlder: () => {},
    allReachesThread: () => false, storeLacksReplies: () => false,
    projectView: () => null, channelReadPosition: () => ({}),
    readFilterKeeps: () => () => true, settleAfterRead: () => {},
    hiddenEmpty: () => false, hidingRead: () => false,
    renderChannelLoading: () => {}, restoreChannelComposer: () => {},
    renderOlderControl: () => {}, restoreScroll: () => {},
    renderCachedTimeline: () => {}, syncUnreadReplies: () => {},
    renderChannelFreshness: () => {}, payThreadEntry: () => {},
    rowsMissDone: () => false, scrollToNewest: () => {}, renderJumpNewest: () => {},
    nudge: (area, delta) => { area.scrollTop += delta; }, toPosition: (area, top) => { area.scrollTop = top; },
    threadCards: () => [], loadDiscordTimeline: async () => {},
    api: async () => null,
    deviceStorage: () => ({ getItem: () => null, setItem: () => {}, removeItem: () => {} }),
    tokenScope: () => "read",
    channelRecord: () => null, timeOfRecord: () => 0,
    threadOfMessage: () => null,
    layoutShown: () => ({ columns: () => false, threadList: () => false, restoring: () => false }),
    stopReading: () => {}, setReadingMode: () => {},
    readRunsForget: () => {},
    viewKey: (view = "main", threadId = null) => (view === "thread" && threadId ? `thread:${threadId}` : view),
    rememberView: () => {}, forgetChosenView: () => {}, settleUiState: () => {},
    payReadCursor: () => {}, readsBusy: () => false, readContext: () => "ctx",
    channelContexts: () => new Map(), listState: () => ({ newestId: null }),
  });
  assert.deepStrictEqual(owner.threadReplies("t1", null), { count: 4, exact: false },
    "the count did not come from the thread's summary");
  assert.equal(owner.threadCount(1, true), "1 reply");
  assert.equal(owner.threadCount(null, false), "Replies");
  assert.equal(owner.inheritAllCover("main"), true, "Main was not inherited from All's cover");
  const cover = canon.views.get("main");
  assert.equal(cover.fromAll, true);
  assert.equal(cover.notice, "", "All's notice came with Main's cover");
  assert.equal(cover.cursor, null, "Main kept All's forward cursor");
});

test("`#1838 vibe-talk-reader-continues-into-thread`: a view switch into or out of a thread carries the read, and only those switches do", async () => {
  const { createChannelViews } = CHANNEL_VIEW;
  const nodes = new Map();
  const el = (id = "") => {
    if (!nodes.has(id)) nodes.set(id, { hidden: false, children: [], scrollTop: 0, clientHeight: 100, placeholder: "",
      setAttribute: () => {}, replaceChildren: () => {}, getBoundingClientRect: () => ({ top: 0, bottom: 100, height: 100 }) });
    return nodes.get(id);
  };
  let columnSide = false;
  let transcripts = false;
  const held = { messages: [], threads: [], selected: null, rows: [], cards: [], seam: [],
    more: false, cursor: null, newest: null, position: null, top: 0, freshness: "fresh",
    freshAt: 0, dismissed: new Set(), readMode: "show" };
  const contexts = new Map();
  const selection = { view: "main", threadId: null, thread: null, origin: null };
  const entry = { threadOwed: null, threadAwaitsRead: false, heldRead: new Set(), readOwed: null, landing: null, backGesture: null, drill: null, drillPlaced: false };
  const canon = { channel: "C1", threads: [], messages: [], views: new Map([["thread:t1", { live: true }]]), dismissed: new Set() };
  const snapshot = { id: "m2", parts: ["m2"], part: 0, block: 3, chunk: null, paused: false };
  const calls = { snapshots: 0, resumed: [], modes: [] };
  let resumeResult = true;
  const owner = createChannelViews({
    el, leftEl: (id) => (id === "post-confirm" ? { hidden: true, getAttribute: () => null } : el(id)),
    columnSide: () => columnSide, transcriptsOpen: () => transcripts,
    channelCanon: () => canon,
    view: () => "discord",
    threading: () => true,
    entryState: () => entry,
    selection: () => selection,
    readMode: () => "show",
    transcriptShown: () => false,
    selectedChannelId: () => "C1",
    heldMessage: () => null,
    providerOfChannel: () => null,
    providersSize: () => 0,
    repliesInThreadCapability: () => false,
    threadOf: () => null,
    rowMessages: () => [],
    renderSideColumn: () => {}, renderThreadSelect: () => {}, renderThreadHeading: () => {},
    followReplyStore: () => {}, markListView: () => {}, paintAllThreadFocus: () => {},
    pinsView: () => ({ only: false }),
    renderOutgoingMessages: () => {}, syncCanonDismissed: () => {}, invalidateDock: () => {},
    timelineRows: () => ({ messages: [], threads: [] }),
    olderPages: () => ({ moreAbove: false, cursor: null }),
    captureScroll: () => null,
    loadState: () => ({ freshAt: 0, freshness: "fresh", generation: 0 }),
    doneState: () => ({ archived: new Set() }),
    idsOf: () => [], shownRowFor: () => null, atBottom: () => true,
    noteDeepLinkReaderMove: () => {}, putDockedReplyAway: () => {},
    replyDocked: () => false, replyColumn: () => null, activeColumn: () => null,
    putRepliesBack: () => {}, dropReplyArrowTap: () => {}, rememberChannelDraft: () => {},
    setPinnedOnly: () => {}, viewOnScreen: () => ({ view: selection.view, thread: selection.threadId, summary: null, origin: null }),
    saveUiState: () => {}, scheduleBackSync: () => {}, voiceCall: () => ({ renderControls: () => {} }),
    threadOutrunsStore: () => false, heldViewRows: () => [],
    drawProjection: () => false, drawHeldRows: () => false,
    setChannelFreshness: () => {}, saveChannelScope: () => {},
    walkCursorOwed: () => false, maybeLoadOlder: () => {},
    allReachesThread: () => false, storeLacksReplies: () => false,
    projectView: () => null, channelReadPosition: () => ({}),
    readFilterKeeps: () => () => true, settleAfterRead: () => {},
    hiddenEmpty: () => false, hidingRead: () => false,
    renderChannelLoading: () => {}, restoreChannelComposer: () => {},
    renderOlderControl: () => {}, restoreScroll: () => {},
    renderCachedTimeline: () => {}, syncUnreadReplies: () => {},
    renderChannelFreshness: () => {}, payThreadEntry: () => {},
    rowsMissDone: () => false, scrollToNewest: () => {}, renderJumpNewest: () => {},
    nudge: () => {}, toPosition: () => {},
    threadCards: () => [], loadDiscordTimeline: async () => {},
    api: async () => null,
    deviceStorage: () => ({}),
    tokenScope: () => "read",
    channelRecord: () => null, timeOfRecord: () => 0,
    threadOfMessage: () => null,
    layoutShown: () => ({ columns: () => false, threadList: () => false, restoring: () => false }),
    stopReading: () => {},
    setReadingMode: (on) => { calls.modes.push(on); },
    readerSnapshot: () => { calls.snapshots += 1; return snapshot; },
    resumeReader: (carried) => { calls.resumed.push(carried); return resumeResult; },
    readRunsForget: () => {},
    viewKey: (view = "main", threadId = null) => (view === "thread" && threadId ? `thread:${threadId}` : view),
    rememberView: () => {}, forgetChosenView: () => {}, settleUiState: () => {},
    payReadCursor: () => {}, readsBusy: () => false, readContext: () => "ctx",
    channelContexts: () => contexts,
    listState: () => ({ newestId: null }),
  });
  contexts.set(JSON.stringify(["C1", "thread", "t1"]), held);
  await owner.changeChannelView("thread", "t1");
  assert.equal(calls.snapshots, 1, "drilling into a thread did not capture the read");
  assert.deepStrictEqual(calls.resumed, [snapshot], "the captured read was not resumed in the thread");
  assert.deepStrictEqual(calls.modes, [true], "a carried read lost reading mode in the switch");

  // Out of the thread by the same rule, and a failed resume turns the mode off.
  selection.view = "thread"; selection.threadId = "t1";
  contexts.set(JSON.stringify(["C1", "main", null]), held);
  resumeResult = false;
  await owner.changeChannelView("main");
  assert.equal(calls.snapshots, 2, "leaving a thread did not capture the read");
  assert.equal(calls.resumed.length, 2, "the captured read was not offered a resume on the way out");
  assert.equal(calls.modes[calls.modes.length - 1], false, "a failed resume left reading mode on");

  // A switch that involves no thread carries nothing.
  selection.view = "main"; selection.threadId = null;
  contexts.set(JSON.stringify(["C1", "flat", null]), held);
  await owner.changeChannelView("flat");
  assert.equal(calls.snapshots, 2, "a Main-to-All switch captured a read it must simply stop");

  // `#3359`: Transcripts stands in for the left column's lists alone. The same
  // render in the right column — a poll, or reopening its thread — must leave
  // that column's log up, or the blank thread outlasts the view.
  selection.view = "thread"; selection.threadId = "t1";
  transcripts = true;
  owner.renderChannelNavigation();
  assert.equal(el("discord-log").hidden, true, "fixture: Transcripts didn't hide its own column's log");
  columnSide = true;
  owner.renderChannelNavigation();
  assert.equal(el("discord-log").hidden, false, "a side render blanked its log under Transcripts on the left");
  transcripts = false;
  owner.renderChannelNavigation();
  assert.equal(el("discord-log").hidden, false);
});

test("`#3469 system-messages-page`: a view switch stops behind whichever step lost the credential, the composer included", async () => {
  // The switch already held one capture, but nobody asked it until
  // the held-rows branches. Clearing Pinned captures in the pin read
  // and syncing pending replies is a second noticing point, so a
  // forget at either left the switch writing the old entry state over
  // the clear, moving the fresh generation itself, and falling
  // through to a timeline read whose fresh capture stood. Restoring
  // the composer is the worst of them, because the draft offer
  // captures while the switch is still holding rows it took earlier,
  // and the held branch then redraws the old credential's rows over
  // the clear. Each case flips the token inside one named step; a
  // fresh capture would stand from then on, so only the held one can
  // stop what follows.
  const { createChannelViews } = CHANNEL_VIEW;
  const run = async ({ flipAt = null, branch = "held" } = {}) => {
    const calls = [];
    let token = "old";
    const hook = (name, answer) => (..._args) => {
      calls.push(name);
      if (flipAt === name) token = "new";
      return answer;
    };
    const nodes = new Map();
    const el = (id = "") => {
      if (!nodes.has(id)) nodes.set(id, { hidden: false, children: [], scrollTop: 0, clientHeight: 100, placeholder: "",
        setAttribute: () => {}, replaceChildren: (...rows) => calls.push(["replace", id, rows.length]),
        getBoundingClientRect: () => ({ top: 0, bottom: 100, height: 100 }) });
      return nodes.get(id);
    };
    const selection = { view: "main", threadId: null, thread: null, origin: null };
    const entry = { threadOwed: "before", threadAwaitsRead: false, heldRead: new Set(), readOwed: null, landing: null, backGesture: null, drill: null, drillPlaced: false };
    const load = { freshAt: 0, freshness: "fresh", generation: 0 };
    const contexts = new Map();
    if (branch === "held") contexts.set(JSON.stringify(["C1", "flat", null]),
      { messages: [{ id: "m1" }], threads: [], selected: null, rows: [{ id: "row" }], cards: [], seam: [],
        more: false, cursor: null, newest: null, position: null, top: 0, freshness: "fresh",
        freshAt: 0, dismissed: new Set(), readMode: "show" });
    const canon = { channel: "C1", threads: [], messages: [],
      views: new Map(branch === "held" ? [["flat", { live: true }]] : []), dismissed: new Set() };
    const rows = { messages: [], threads: [] };
    const older = { moreAbove: false, cursor: null };
    const done = { archived: new Set() };
    const list = { newestId: null };
    const owner = createChannelViews({
      el, leftEl: (id) => (id === "post-confirm" ? { hidden: true, getAttribute: () => null } : el(id)),
      columnSide: () => false, transcriptsOpen: () => false,
      channelCanon: () => canon, view: () => "discord", threading: () => true,
      entryState: () => entry, selection: () => selection, readMode: () => "show",
      transcriptShown: () => false, selectedChannelId: () => "C1", heldMessage: () => null,
      providerOfChannel: () => null, providersSize: () => 0, repliesInThreadCapability: () => false,
      threadOf: () => null, rowMessages: () => [],
      renderSideColumn: () => {}, renderThreadSelect: () => {}, renderThreadHeading: () => {},
      followReplyStore: () => {}, markListView: () => {}, paintAllThreadFocus: () => {},
      pinsView: () => ({ only: false }),
      renderOutgoingMessages: () => {}, syncCanonDismissed: () => {}, invalidateDock: () => {},
      timelineRows: () => rows, olderPages: () => older, captureScroll: () => null,
      loadState: () => load, doneState: () => done,
      idsOf: () => [], shownRowFor: () => null, atBottom: () => true,
      noteDeepLinkReaderMove: () => {}, putDockedReplyAway: () => {},
      replyDocked: () => false, replyColumn: () => null, activeColumn: () => null,
      putRepliesBack: () => {}, dropReplyArrowTap: () => {}, rememberChannelDraft: () => {},
      setPinnedOnly: hook("pinned"),
      viewOnScreen: () => ({ view: selection.view, thread: selection.threadId, summary: null, origin: null }),
      saveUiState: () => {}, scheduleBackSync: () => {}, voiceCall: () => ({ renderControls: () => {} }),
      threadOutrunsStore: () => false,
      heldViewRows: () => (branch === "heldRows" ? [{ id: "m1" }] : []),
      drawProjection: hook("projection", false),
      drawHeldRows: hook("drawHeldRows", branch === "heldRows"),
      setChannelFreshness: () => {}, saveChannelScope: hook("saveScope"),
      walkCursorOwed: () => false, maybeLoadOlder: hook("maybeOlder"),
      allReachesThread: () => false, storeLacksReplies: () => false,
      projectView: () => null, channelReadPosition: () => ({}),
      readFilterKeeps: () => () => true, settleAfterRead: () => {},
      hiddenEmpty: () => false, hidingRead: () => false,
      renderChannelLoading: () => {}, restoreChannelComposer: hook("composer"),
      renderOlderControl: hook("olderControl"), restoreScroll: () => {},
      renderCachedTimeline: hook("cached"), syncUnreadReplies: hook("syncUnread"),
      renderChannelFreshness: () => {}, payThreadEntry: hook("payEntry"),
      syncPendingReplies: hook("sync"), refilterSearch: hook("refilter"),
      captureCredential: () => { const held = token; return () => token === held; },
      rowsMissDone: () => false, scrollToNewest: () => {}, renderJumpNewest: () => {},
      nudge: () => {}, toPosition: () => {}, threadCards: () => [],
      loadDiscordTimeline: async () => { calls.push("load"); },
      api: async () => null, deviceStorage: () => ({}), tokenScope: () => "read",
      channelRecord: () => null, timeOfRecord: () => 0, threadOfMessage: () => null,
      layoutShown: () => ({ columns: () => false, threadList: () => false, restoring: () => false }),
      stopReading: () => {}, setReadingMode: () => {}, readRunsForget: () => {},
      viewKey: (view = selection.view, threadId = selection.threadId) =>
        (view === "thread" && threadId ? `thread:${threadId}` : view),
      rememberView: () => {}, forgetChosenView: () => {}, settleUiState: () => {},
      payReadCursor: hook("cursor"), readsBusy: () => false, readContext: () => "ctx",
      channelContexts: () => contexts, listState: () => list,
    });
    await owner.changeChannelView("flat");
    return { calls, selection, entry, load,
      count: (name) => calls.filter((call) => call === name).length,
      named: (...names) => calls.filter((call) => names.includes(call)) };
  };
  // The controls first, so a case below can't pass on a switch that
  // never did the work in the first place.
  const whole = await run();
  assert.deepStrictEqual(whole.named("sync", "composer", "syncUnread", "payEntry", "refilter"),
    ["sync", "composer", "syncUnread", "sync", "payEntry", "refilter"],
    "fixture: an ordinary held switch didn't run whole");
  const bare = await run({ branch: "nothing" });
  assert.equal(bare.count("load"), 1, "fixture: a view with nothing to draw wasn't read");

  const pinned = await run({ flipAt: "pinned" });
  assert.deepStrictEqual(pinned.calls, ["pinned"],
    "a switch whose pin read forgot went on switching");
  assert.deepStrictEqual([pinned.selection.view, pinned.load.generation], ["main", 0],
    "the old switch wrote its selection or moved the fresh generation");

  const synced = await run({ flipAt: "sync" });
  assert.deepStrictEqual(synced.calls, ["pinned", "sync"]);
  assert.deepStrictEqual([synced.entry.threadOwed, synced.load.generation], ["before", 0],
    "a forget in the pending-reply sync still let the entry state and generation move");

  const cursor = await run({ flipAt: "cursor" });
  assert.ok(!cursor.calls.some((call) => Array.isArray(call) && call[0] === "replace"),
    "held rows were drawn over a clear that ran before them");
  assert.equal(cursor.count("composer"), 0);

  // The composer, with rows held: nothing of the held branch runs,
  // and the one sync is the switch's opening one.
  const composer = await run({ flipAt: "composer" });
  assert.deepStrictEqual(
    composer.named("olderControl", "cached", "syncUnread", "payEntry", "refilter", "load"), [],
    "a forget inside the draft offer still let the held branch redraw the old rows");
  assert.equal(composer.count("sync"), 1, "the held branch synced pending replies under the replacement");
  // And with nothing held, which is the fallthrough the review named:
  // the branches can't be taken after a forget, so the read at the
  // tail is where an unasked switch read the channel unproved.
  const composerBare = await run({ flipAt: "composer", branch: "nothing" });
  assert.equal(composerBare.count("load"), 0, "the switch fell through to an unproved timeline read");

  // Inside the branches, where the guard has to sit in front of the
  // helper that captures afresh rather than behind it.
  const entry = await run({ flipAt: "payEntry" });
  assert.deepStrictEqual(entry.named("refilter", "load"), [],
    "paying the entry forgot, and the search was re-filtered under the replacement");
  const behind = await run({ flipAt: "payEntry", branch: "heldRows" });
  assert.equal(behind.count("load"), 0,
    "paying the entry forgot, and the read behind the held rows went out anyway");
  const behindWhole = await run({ branch: "heldRows" });
  assert.equal(behindWhole.count("load"), 1, "fixture: held rows weren't read behind");
});

test("`#624 voice-page-modularity`: reply counts by pointer and the unanswered root, from the module alone", () => {
  const { createReplyCounts } = CHANNEL_VIEW;
  const canon = { channel: "c1", scope: null, dismissed: new Set(), views: new Map(), threads: [],
    messages: [
      { id: "r1", thread: { id: "t1", is_root: true, reply_count: 0, reply_count_exact: true, root_message_id: "r1" } },
      { id: "a1", reply_to: "r1", timestamp: "2026-01-01T00:00:01Z", thread: { id: "t1", is_root: false, root_message_id: "r1" } },
      { id: "a2", reply_to: "r1", timestamp: "2026-01-01T00:00:02Z" },
      { id: "b1", reply_to: "r1", timestamp: "2026-01-01T00:00:03Z", thread: { id: "t1", is_root: false, root_message_id: "r1", broadcast: true } },
      { id: "o1", timestamp: "2026-01-01T00:00:04Z" },
      { id: "a3", reply_to: "o1", timestamp: "2026-01-01T00:00:05Z" },
    ] };
  const noop = () => {};
  const owner = createReplyCounts({
    answeredElsewhere: () => false, cardSplit: () => false,
    el: () => ({ children: [], hidden: false }), focusMinimally: noop,
    gatherCount: () => ({ count: 0, exact: true }), guardQuietly: (fn) => fn,
    hiddenEmpty: () => false, hidingRead: () => false,
    idsOf: (row) => row.ids || [], inColumn: (_c, fn) => fn(), inThisColumn: (fn) => fn,
    inView: () => false, knownChannel: () => null,
    listState: () => ({ outgoingKey: "" }), openReadRun: noop, openThread: noop,
    openThreadChoice: () => null, openThreadRootId: () => null, outgoingReplyKey: () => "",
    paintThreadStrip: noop, pendingInto: () => 0, quoteLabelFits: () => true,
    renderScrollTools: noop, replyArrows: () => ({ countsDrawn: false }), revealRow: noop,
    rootInward: () => false, rowHolding: () => null, rowMessages: (row) => row.messages || [],
    rowShown: () => true, seekMessage: async () => {}, selectedChannelId: () => "c1",
    selection: () => ({ view: "main", threadId: null }), sentFromThisPage: () => false,
    setSearchOpen: noop, setStatus: noop, shownNode: () => true,
    stillToDo: () => true, threadCount: (n) => `${n}`, threadHue: () => "1",
    threadReplyCount: () => null, timeOf: (m) => Date.parse(m && m.timestamp) || NaN,
    viewKey: (view, threadId) => (view === "thread" && threadId ? `thread:${threadId}` : view),
    channelStore: () => ({ current: () => canon }), providerFacts: { threading: () => true }, broadcastSupported: () => true,
    columns: () => ({ main: null, side: null }), layoutShown: () => ({ columns: () => false }),
    outbox: () => ({ values: () => [] }), outboxDispatch: () => ({ retryPending: () => false }),
    quoteOwner: () => ({ held: () => null }),
  });
  assert.equal(owner.unansweredRoot(canon.messages[0], 0, 0, null), true, "a root with a zero count was not unanswered");
  assert.equal(owner.unansweredRoot(canon.messages[0], 0, 1, null), false, "a held reply left the root unanswered");
  const rootRow = { ids: ["r1"], messages: [canon.messages[0]] };
  const { replies } = owner.heldReplies([rootRow]);
  // a1 (thread-only) and b1 (broadcast) name their own thread's root: the chips count them, not
  // Reply (N). a2 is main-only (`#1165`): naming the root from the channel alone counts nowhere.
  assert.deepStrictEqual([...(replies.get("r1") || new Map()).keys()], [], "a main-only reply counted toward the thread");
  assert.deepStrictEqual([...(replies.get("o1") || new Map()).keys()], ["a3"], "a reply to an ordinary message no longer counted");
  const tally = owner.replyTally();
  assert.equal(tally.threads.get("t1").held, 2, "the tally did not hold the thread-only and broadcast replies");
});

test("`#624 voice-page-modularity`: removals and the placing wait, from the module alone", () => {
  const { createPlacing } = CHANNEL_VIEW;
  const canon = { channel: "c1", scope: null, messages: [], threads: [], views: new Map(), dismissed: new Set(),
    hasThreads: false, unplaced: new Set(), unplacedSince: new Map(), unplacedAnswered: new Set(),
    removed: new Map(), complete: null, replyGaps: new Map(), passedOver: new Set(), settledByDone: new Map() };
  canon.messages.push({ id: "m1" });
  let waits = true;
  const owner = createPlacing({
    channelStore: () => ({ current: () => canon }), providerFacts: { threading: () => true },
    broadcastSupported: () => false,
    unplacedArrivals: () => ({ count: () => 0 }),
    placingReadInFlight: () => ({ busy: () => false, begin: () => {}, end: () => {} }),
    readOrder: () => ({ asked: () => 7 }),
    readHolds: () => ({ channelWaits: () => waits }),
    liveEvents: () => ({ seen: () => 0, news: () => 0, removals: () => 0 }),
    abandonedReads: () => ({ holdKey: () => "k", abandon: () => null }),
    channelReads: () => ({ busy: () => false }), copyLedger: () => ({}),
    timelineReader: () => ({ readTimeline: async () => ({}) }),
    columns: () => ({ main: null, side: null }), jumpNewestWanted: () => ({ discord: false }),
    timelineReconcileMs: 1, readTimeoutMs: () => 1, hiddenNow: () => false,
    eachColumn: () => {}, el: () => ({ children: [] }),
    foldTimelineDelta: () => true, foldTimelinePage: () => {},
    hiddenEmpty: () => false, hidingRead: () => false, inColumn: (_c, fn) => fn(),
    isCursorRefusal: () => false, noteArchived: () => {}, projectView: () => null,
    readFilterKeeps: () => () => true, renderCachedTimeline: () => {},
    renderChannelNavigation: () => {}, renderScrollTools: () => {}, saveChannelScope: () => {},
    selectedChannelId: () => "c1", selection: () => ({ view: "main", threadId: null }),
    sentNumberOf: () => 0, settleAfterRead: () => {}, syncUnreadReplies: () => {},
    timelineRows: () => ({ messages: [] }), viewKey: (view) => view,
    within: async (_ms, fn) => fn(), channelReadPosition: () => ({}), catchUpFromAll: () => {},
  });
  assert.equal(owner.placeUnplacedWaits("c1"), true, "the placing read did not wait on a held read");
  waits = false;
  assert.equal(owner.placeUnplacedWaits("c1"), false, "the placing read still waited with nothing held");
  canon.removed.set("m1", 1);
  assert.equal(owner.removedUpstream("m1"), true, "a removed message was not said removed upstream");
  assert.equal(owner.removedUpstream("other"), false, "a message nobody removed was said removed upstream");
});

test("`#2843`: a dated placing answer places what it carries and answers for nothing it lacks, folded or not", () => {
  const { createPlacing } = CHANNEL_VIEW;
  const make = () => {
    const canon = { channel: "c1", scope: null,
      messages: [{ id: "a", timestamp: "2026-10-01T00:00:01Z" }, { id: "b", timestamp: "2026-10-01T00:00:02Z" }],
      threads: [], views: new Map(), dismissed: new Set(), hasThreads: true,
      unplaced: new Set(["a", "b"]), unplacedSince: new Map([["a", 1], ["b", 1]]),
      unplacedAnswered: new Set(), removed: new Map(), complete: null, replyGaps: new Map(),
      passedOver: new Set(), settledByDone: new Map() };
    const owner = createPlacing({
      channelStore: () => ({ current: () => canon }), providerFacts: { threading: () => true },
      unplacedArrivals: () => ({ count: () => 2 }),
      placingReadInFlight: () => ({ busy: () => false, begin: () => {}, end: () => {} }),
      readOrder: () => ({ asked: () => 7 }),
      readHolds: () => ({ channelWaits: () => false }),
      liveEvents: () => ({ seen: () => 0, news: () => 0, removals: () => 0 }),
      abandonedReads: () => ({ holdKey: () => "k", abandon: () => null }),
      channelReads: () => ({ busy: () => false }),
      copyLedger: () => ({ copyOlderThan: () => false, buildCopyOn: () => {}, orderCopy: () => {} }),
      timelineReader: () => ({ readTimeline: async () => ({}) }),
      columns: () => ({ main: null, side: null }), jumpNewestWanted: () => ({ discord: false }),
      timelineReconcileMs: 1, readTimeoutMs: () => 1, hiddenNow: () => false,
      eachColumn: () => {}, el: () => ({ children: [] }),
      foldTimelineDelta: () => true,
      // The real fold's part in this: a carried row leaves `unplaced` (held in
      // tests/js/core/channels.test.mjs); a page with rows covers All.
      foldTimelinePage: (payload) => {
        for (const m of payload.messages || []) canon.unplaced.delete(String(m.id));
        if ((payload.messages || []).length) canon.views.set("flat", {});
      },
      hiddenEmpty: () => false, hidingRead: () => false, inColumn: (_c, fn) => fn(),
      isCursorRefusal: () => false, noteArchived: () => {}, projectView: () => null,
      readFilterKeeps: () => () => true, renderCachedTimeline: () => {},
      renderChannelNavigation: () => {}, renderScrollTools: () => {}, saveChannelScope: () => {},
      selectedChannelId: () => "c1", selection: () => ({ view: "main", threadId: null }),
      sentNumberOf: () => 0, settleAfterRead: () => {}, syncUnreadReplies: () => {},
      timelineRows: () => ({ messages: [] }), viewKey: (view) => view,
      within: async (_ms, fn) => fn(), channelReadPosition: () => ({}), catchUpFromAll: () => {},
    });
    const read = { key: "k", channel: "c1", canon, sent: null, seen: 2, sentAt: 0, live: 0, news: 0,
      number: 7, held: new Map(canon.messages.map((m) => [m.id, m])), removals: 0 };
    return { canon, owner, read };
  };
  const dated = { refresh_failed: "from the copy",
    messages: [{ id: "a", timestamp: "2026-10-01T00:00:01Z", thread: { id: "t", is_root: false } }] };
  // Folded: the carried reply places; the one the copy lacks is still to ask for.
  const folded = make();
  assert.equal(folded.owner.landPlacingRead({ ...dated }, folded.read), true);
  assert.deepStrictEqual([...folded.canon.unplaced], ["b"]);
  assert.deepStrictEqual([...folded.canon.unplacedAnswered], [],
    "a dated folded placing answer marked an uncarried message answered");
  // Not folded (`placeFromAnswer`): the same, and the carried copy takes its record.
  const loose = make();
  loose.owner.placeFromAnswer({ ...dated }, loose.read);
  assert.deepStrictEqual([...loose.canon.unplaced], ["b"]);
  assert.equal(loose.canon.messages.find((m) => m.id === "a").thread.id, "t",
    "a dated unfolded answer did not place the row it carried");
  assert.deepStrictEqual([...loose.canon.unplacedAnswered], [],
    "a dated unfolded placing answer marked an uncarried message answered");
  // Negative control: a fresh answer does answer for what it lacks.
  loose.owner.placeFromAnswer({ messages: [] }, loose.read);
  assert.deepStrictEqual([...loose.canon.unplacedAnswered], ["b"]);
  // A dated empty folded answer over an uncovered All neither crashes on the
  // cover it did not make nor answers for anything.
  const empty = make();
  assert.equal(empty.owner.landPlacingRead({ refresh_failed: "being read", messages: [] }, empty.read), true);
  assert.deepStrictEqual([...empty.canon.unplacedAnswered], []);
});

test("`#1144 scrollback-typing-jump`: the scroll trace wraps, rings and restores, from the module alone", () => {
  const { createScrollTrace, SCROLL_TRACE_MAX_ENTRIES } = CHANNEL_VIEW;
  // A stand-in Element.prototype: scrollTop kept per node, the three methods moving it.
  const proto = {};
  Object.defineProperty(proto, "scrollTop", {
    configurable: true,
    get() { return this._top || 0; },
    set(value) { this._top = value; },
  });
  const heldTop = Object.getOwnPropertyDescriptor(proto, "scrollTop");
  proto.scrollTo = function (...args) {
    const top = typeof args[0] === "object" && args[0] !== null ? args[0].top : args[1];
    if (typeof top === "number") this._top = top;
  };
  proto.scrollBy = function (...args) {
    const top = typeof args[0] === "object" && args[0] !== null ? args[0].top : args[1];
    if (typeof top === "number") this._top = (this._top || 0) + top;
  };
  proto.scrollIntoView = function () {};
  const [heldTo, heldBy, heldInto] = [proto.scrollTo, proto.scrollBy, proto.scrollIntoView];
  const area = (id) => {
    const listeners = new Map();
    return Object.assign(Object.create(proto), {
      id, scrollHeight: 5000, clientHeight: 600, _listeners: listeners,
      addEventListener: (type, fn) => listeners.set(type, fn),
      removeEventListener: (type) => listeners.delete(type),
      contains: (other) => other._inside === id,
      getBoundingClientRect: () => ({ top: 10, bottom: 610, width: 300, height: 600 }),
    });
  };
  const main = area("scroll-area");
  const side = area("side-scroll");
  const composer = { getBoundingClientRect: () => ({ top: 700, bottom: 760, width: 390, height: 60 }) };
  const page = { "scroll-area": main, "side-scroll": side, "channel-composer": composer };
  let clock = 1000;
  const trace = createScrollTrace({
    lookup: (id) => page[id] ?? null,
    activeElement: () => ({ id: "channel-compose-text" }),
    viewport: () => ({ height: 500, offsetTop: 120 }),
    anchor: () => ({ id: "m-1", offset: -4 }),
    elementPrototype: () => proto,
    now: () => clock,
    stack: () => "Error\n at taker (a:1:1)\n at wrapper (b:2:2)\n at asker (c:3:3)\n at caller (d:4:4)",
  });
  main.scrollTop = 50; // Before the start: nothing is traced.
  trace.start();
  trace.start(); // Twice is once: no double wrap, so one write is one entry.
  clock = 1100; main.scrollTop = 200;
  const stray = Object.assign(Object.create(proto), { id: "elsewhere", scrollHeight: 10, clientHeight: 5 });
  stray.scrollTop = 5; // Not a list: its writes are not traced...
  clock = 1200; stray.scrollIntoView(); // ...but asking to show it is.
  clock = 1300; side.scrollBy({ top: 40 });
  clock = 1400; side._top = 90; side._listeners.get("scroll")();
  let entries = JSON.parse(trace.report()).entries;
  assert.deepStrictEqual(entries.map(({ kind, id, from, to }) => [kind, id, from, to]), [
    ["write", "scroll-area", 50, 200],
    ["into", "elsewhere", null, null],
    ["write", "side-scroll", 0, 40],
    ["scroll", "side-scroll", 40, 90],
  ]);
  assert.equal(entries[0].stack, "at asker (c:3:3) | at caller (d:4:4)");
  assert.equal(entries[0].focus, "channel-compose-text");
  assert.deepStrictEqual([entries[0].composer, entries[0].vv, entries[0].anchor],
    [{ top: 700, bottom: 760, width: 390, height: 60 }, { height: 500, offsetTop: 120 }, { id: "m-1", offset: -4 }]);
  assert.equal(JSON.parse(trace.report()).startedAt, 1000);
  // The ring: a full minute of writes keeps the newest SCROLL_TRACE_MAX_ENTRIES, and a write a
  // minute past the held ones leaves it holding that write alone.
  for (let at = 0; at < SCROLL_TRACE_MAX_ENTRIES + 5; at += 1) { clock = 2000 + at; main.scrollTop = at; }
  entries = JSON.parse(trace.report()).entries;
  assert.equal(entries.length, SCROLL_TRACE_MAX_ENTRIES);
  assert.equal(entries[entries.length - 1].to, SCROLL_TRACE_MAX_ENTRIES + 4);
  clock += 61_000; main.scrollTop = 7;
  assert.deepStrictEqual(JSON.parse(trace.report()).entries.map(({ to }) => to), [7]);
  // Stopping puts every piece back as it was, takes the listeners down, and ends the tracing.
  trace.stop();
  assert.deepStrictEqual(
    [proto.scrollTo, proto.scrollBy, proto.scrollIntoView, Object.getOwnPropertyDescriptor(proto, "scrollTop").get,
      Object.getOwnPropertyDescriptor(proto, "scrollTop").set, side._listeners.size],
    [heldTo, heldBy, heldInto, heldTop.get, heldTop.set, 0]);
  clock += 10; main.scrollTop = 999;
  assert.deepStrictEqual(JSON.parse(trace.report()).entries.map(({ to }) => to), [7],
    "what was traced stays for the report, and nothing joins it");
  assert.equal(main.scrollTop, 999, "the write itself still landed");
});

test("`#1208 scroll-trace-layout-shift`: shifts, replacements and a lost selection are traced and sent by themselves", () => {
  const { createScrollTrace } = CHANNEL_VIEW;
  const proto = {};
  Object.defineProperty(proto, "scrollTop", {
    configurable: true,
    get() { return this._top || 0; },
    set(value) { this._top = value; },
  });
  proto.scrollTo = function () {};
  proto.scrollBy = function () {};
  proto.scrollIntoView = function () {};
  const listenersOf = () => {
    const map = new Map();
    return {
      addEventListener: (type, fn) => map.set(type, [...(map.get(type) || []), fn]),
      removeEventListener: (type, fn) => map.set(type, (map.get(type) || []).filter((each) => each !== fn)),
      fire: (type) => { for (const fn of map.get(type) || []) fn(); },
      count: (type) => (map.get(type) || []).length,
    };
  };
  const main = Object.assign(Object.create(proto), {
    id: "scroll-area", scrollHeight: 5000, clientHeight: 600, ...listenersOf(),
    contains: () => false, getBoundingClientRect: () => ({ top: 0, bottom: 600, width: 300, height: 600 }),
  });
  const log = Object.assign(Object.create(proto), { id: "discord-log", ...listenersOf() });
  const page = { "scroll-area": main, "channel-composer": null };
  const doc = listenersOf();
  let clock = 10000;
  let sel = { collapsed: true, length: 0, desc: "" };
  const sent = [];
  let shiftRun = null;
  let mutationRun = null;
  const heldPO = globalThis.PerformanceObserver;
  const heldMO = globalThis.MutationObserver;
  globalThis.PerformanceObserver = class { constructor(run) { shiftRun = run; } observe() {} disconnect() { shiftRun = null; } };
  globalThis.MutationObserver = class { constructor(run) { mutationRun = run; } observe() {} disconnect() { mutationRun = null; } };
  try {
    const trace = createScrollTrace({
      lookup: (id) => page[id] ?? null,
      activeElement: () => null,
      viewport: () => ({ height: 600, offsetTop: 0 }),
      anchor: () => ({ id: "m-1", offset: 0 }),
      elementPrototype: () => proto,
      now: () => clock,
      stack: () => "Error\n at taker (a:1:1)\n at wrapper (b:2:2)\n at asker (c:3:3)",
      containers: () => [log],
      documentTarget: () => doc,
      selection: () => sel,
      autoSend: (text) => sent.push(text),
    });
    trace.start();
    const row = (id) => ({
      tagName: "LI", id: "", getAttribute: (name) => (name === "data-id" ? id : null), querySelector: () => null,
    });
    // A shift with a hand just in it is traced but never sent by itself.
    doc.fire("pointerdown");
    clock = 10100;
    shiftRun({ getEntries: () => [{ value: 0.2, hadRecentInput: true, sources: [{ node: row("m-9"), previousRect: { x: 0, y: 300, width: 300, height: 40 }, currentRect: { x: 0, y: 320, width: 300, height: 40 } }] }] });
    assert.equal(sent.length, 0, "a shift after the reader's own touch posted itself");
    // A shift nobody made: traced with its sources, and sent at once - once a minute.
    clock = 11000;
    shiftRun({ getEntries: () => [{ value: 0.05, hadRecentInput: false, sources: [{ node: row("m-9"), previousRect: { x: 0, y: 300, width: 300, height: 40 }, currentRect: { x: 0, y: 260, width: 300, height: 40 } }] }] });
    assert.equal(sent.length, 1, "a qualifying shift did not post the trace by itself");
    clock = 12000;
    shiftRun({ getEntries: () => [{ value: 0.05, hadRecentInput: false, sources: [] }] });
    assert.equal(sent.length, 1, "a second qualifying shift inside the minute posted again");
    // A row replaced for the same message, and a selection lost with no hand in it.
    clock = 13000;
    mutationRun([{ removedNodes: [row("m-9")], addedNodes: [row("m-9")] }]);
    sel = { collapsed: false, length: 12, desc: "m-9" };
    doc.fire("selectionchange");
    sel = { collapsed: true, length: 0, desc: "" };
    clock = 71500;
    doc.fire("selectionchange");
    assert.equal(sent.length, 2, "a lost selection did not post the trace by itself");
    // The ring holds the last minute: the touched shift and the first qualifying one are gone.
    const entries = JSON.parse(trace.report()).entries;
    assert.deepStrictEqual(entries.map(({ kind }) => kind), ["shift", "mutate", "selection"]);
    assert.equal(entries[0].value, 0.05);
    assert.equal(entries[0].input, false);
    assert.match(entries[1].stack, /m-9 removed LI#\[m-9\] added LI#\[m-9\]/);
    assert.match(entries[2].stack, /was m-9 len 12/);
    assert.ok(!("text" in entries[2]) && !JSON.stringify(entries[2]).includes("twelve chars!"), "selection words were traced");
    // `#1224 mention-jump-in-view`: a jump target lost is noted, and posts itself a minute on.
    clock = 140000;
    trace.noteJumpLost("m-9");
    const jumped = JSON.parse(trace.report()).entries.at(-1);
    assert.equal(jumped.kind, "jump-lost");
    assert.equal(jumped.stack, "m-9");
    assert.equal(sent.length, 3, "a lost jump target did not post the trace by itself");
    trace.stop();
    assert.equal(doc.count("selectionchange"), 0, "stopping left the selection listener up");
  } finally {
    globalThis.PerformanceObserver = heldPO;
    globalThis.MutationObserver = heldMO;
  }
});

test("`#1186 two-column-splitter`: the separator drags, clamps, keeps each column's place, and resets, from the module alone", () => {
  const { createColumnSplitter } = CHANNEL_VIEW;
  const clampSplit = (value) => {
    const n = Number(value);
    return Number.isFinite(n) ? Math.min(70, Math.max(30, Math.round(n))) : 50;
  };
  const attrs = new Map();
  const separator = {
    setAttribute: (name, value) => attrs.set(name, String(value)),
    setPointerCapture: () => {},
    focus: () => {},
    getBoundingClientRect: () => ({ left: 0, width: 1000 }),
  };
  const vars = new Map();
  const screenMain = {
    style: { setProperty: (name, value) => vars.set(name, value), cursor: "" },
    setPointerCapture: () => {},
    getBoundingClientRect: () => ({ left: 0, width: 1000 }),
  };
  const kept = [];
  const places = { main: { seen: [{ ids: ["m1"], top: 100 }] }, side: { seen: [{ ids: ["s1"], top: 200 }] } };
  const restored = [];
  let working = "main";
  const splitter = createColumnSplitter({
    lookup: (id) => (id === "column-splitter" ? separator : screenMain),
    keep: (value) => kept.push(value),
    clampSplit,
    defaultSplit: 50,
    columnsOn: () => true,
    mainColumn: () => "main",
    sideColumn: () => "side",
    inColumn: (column, act) => { const before = working; working = column; try { return act(); } finally { working = before; } },
    readerPlace: () => places[working],
    keepReaderPlace: (place) => { restored.push([working, place]); return true; },
    scheduleColumnLinks: () => {},
  });
  assert.equal(splitter.apply(140), 70, "apply did not clamp to the widest split");
  assert.equal(vars.get("--two-column-split"), "70%");
  assert.equal(attrs.get("aria-valuenow"), "70");
  splitter.apply(50);
  // A press away from the boundary claims nothing; one on it begins the drag.
  assert.equal(splitter.down({ pointerId: 1, clientX: 100 }), false, "a press off the boundary claimed the drag");
  assert.equal(splitter.down({ pointerId: 1, clientX: 500 }), true, "a press on the boundary did not claim the drag");
  // A drag to 300px of a 1000px screen: the percentage floor (30) and the pixel floor agree.
  restored.length = 0;
  splitter.move({ clientX: 300 });
  assert.equal(splitter.split(), 30);
  assert.deepStrictEqual(restored, [["main", places.main], ["side", places.side]],
    "the drag did not put each column's reader back on the place it read before the width changed");
  // Past the right edge the left column stops at its widest, never wider.
  splitter.move({ clientX: 990 });
  assert.equal(splitter.split(), 70);
  splitter.up();
  assert.deepStrictEqual(kept, [70], "the split was not kept once, where the drag stopped");
  // The keys move it a point at a time and keep as they go; double-click is half and half again.
  splitter.key({ key: "ArrowLeft", preventDefault: () => {} });
  assert.equal(splitter.split(), 69);
  assert.equal(splitter.doubleClick({ clientX: 100 }), false, "a double-click off the boundary reset the split");
  assert.equal(splitter.doubleClick({ clientX: 690 }), true);
  assert.equal(splitter.split(), 50);
  assert.equal(kept[kept.length - 1], 50);
});

test("`#624 voice-page-modularity`: a column's older-pages record and the channel seam, from the module alone", () => {
  const { createOlderPages, freshOlderPages } = CHANNEL_VIEW;
  const a = freshOlderPages(); const b = freshOlderPages();
  a.cursor = "x";
  assert.equal(b.cursor, null, "a fresh column shared its older pages");
  assert.deepStrictEqual(freshOlderPages(), { moreAbove: false, cursor: null, inFlight: false, step: null, deferred: false,
    pendingAt: null, failedAt: null, walkEndedAt: null, walkEndedOk: false });
  const seen = [];
  const summary = { replaceChildren: (...kids) => seen.push(kids) };
  const owner = createOlderPages({
    activeColumn: () => ({ older: a }),
    el: () => summary,
    transcript: () => ({ seam: (label, detail) => ({ label, detail }) }),
  });
  assert.equal(owner.olderPages(), a, "olderPages was not the column's own record");
  owner.renderChannelSeam("12 messages");
  assert.equal(seen.length, 1);
  assert.equal(seen[0][0].label, "12 messages");
  assert.match(seen[0][0].detail, /Older messages load as you scroll up/);
  assert.equal(typeof owner.plainReach.gapFrom, "function");
});

test("`#624 voice-page-modularity`: which view a channel opens in and the saved place, from the module alone", () => {
  const { createOpeningView } = CHANNEL_VIEW;
  const store = new Map();
  const recordState = {
    chosen: { channelView: "thread", thread: { id: "t1", origin: "main", summary: null } },
    place: null, forgotten: 0,
  };
  const threadKnown = new Set(["t1"]);
  const canon = { channel: "c1", scope: null, messages: [], dismissals: [], dismissed: new Set(),
    views: new Map(), threads: [], hasThreads: false,
    unplaced: new Set(), unplacedSince: new Map(), unplacedAnswered: new Set(),
    removed: new Map(), complete: null, replyGaps: new Map(), settledByDone: new Map() };
  const owner = createOpeningView({
    uiState: () => ({
      chosenView: () => recordState.chosen, chosenViewsHeld: () => [],
      forgetChosen: () => { recordState.forgotten += 1; recordState.chosen = undefined; },
      setChosen: () => {}, remember: () => {}, heldPlace: () => recordState.place,
      holdPlace: (held) => { recordState.place = held; }, settled: () => true,
      saved: () => null,
    }),
    providerFacts: { threading: () => true },
    reopenedViews: ["main", "flat", "thread"], uiStateKey: "k", uiStateVersion: 1, uiStateChars: 100000,
    channelStore: () => ({ current: () => canon }), threadPresence: () => ({ forget: () => {} }),
    columns: () => ({ main: null, side: null }), readModes: () => ({ hiding: () => false, mode: () => "show" }),
    screens: () => ({ screen: () => "main", view: () => "discord" }), columnWork: () => ({ side: () => false }),
    messageCache: () => ({ storedExactly: (k, v) => store.set(k, v) }),
    captureScroll: () => ({ pinned: false, anchor: null, top: 0 }), channelContextKey: () => "c1",
    deepLinkFromAddress: () => null, deepLinkReaderMoved: () => false,
    el: () => ({ }), idsOf: () => [], inColumn: (_c, fn) => fn(), listPlaceTop: () => 0,
    loadCanon: () => {}, renderColumns: () => {}, restoreChannelComposer: () => {},
    restoreScroll: () => {}, scheduleBackSync: () => {}, selectedChannelId: () => "c1",
    selection: () => ({ view: "flat", thread: null, threadId: null, origin: "main" }),
    token: () => "t", tokenFingerprint: () => "f", upsertThreadSummary: () => {},
    viewKey: (view, threadId) => (view === "thread" ? `thread:${threadId}` : view),
    visibleList: () => ({ children: [] }),
    windowStorage: () => ({ getItem: (k) => store.get(k) ?? null, setItem: (k, v) => store.set(k, v), removeItem: (k) => store.delete(k) }),
    deepLinks: () => ({ applied: () => true }), sideColumnUp: () => false,
  });
  canon.messages.push({ id: "m1", thread: { id: "t1", is_root: false, root_message_id: "r1" } });
  assert.deepStrictEqual(owner.openingChannelView(), { view: "thread", thread: "t1", summary: null, origin: "main" },
    "the chosen thread did not reopen");
  recordState.chosen = { channelView: "thread", thread: { id: "gone", origin: "main", summary: null } };
  assert.deepStrictEqual(owner.openingChannelView(), { view: "flat", thread: null, summary: null, origin: "flat" },
    "a lost thread was reopened instead of the default");
  assert.equal(recordState.forgotten, 1, "the lost thread was not forgotten as it was passed over");
  assert.equal(owner.defaultChannelView(), "flat");
});

test("`#624 voice-page-modularity`: a reopen enters the saved view and pays its one read, from the module alone", () => {
  const { createOpeningView } = CHANNEL_VIEW;
  const record = [];
  const store = new Map();
  const state = { settled: false, owed: null, view: "voice", token: "t", freshAt: 5 };
  const canon = { channel: "c1", scope: null, messages: [], dismissals: [], dismissed: new Set(),
    views: new Map(), threads: [], hasThreads: false,
    unplaced: new Set(), unplacedSince: new Map(), unplacedAnswered: new Set(),
    removed: new Map(), complete: null, replyGaps: new Map(), settledByDone: new Map() };
  const owner = createOpeningView({
    uiState: () => ({
      chosenView: () => undefined, chosenViewsHeld: () => [], forgetChosen: () => {},
      setChosen: () => {}, remember: () => record.push("remember"), heldPlace: () => null,
      holdPlace: () => {}, settled: () => state.settled,
      settle: () => { state.settled = true; record.push("settle"); },
      saved: () => ({ channel: "c1", view: "discord", place: null }),
    }),
    providerFacts: { threading: () => false },
    reopenedViews: ["main", "flat", "thread"], uiStateKey: "k", uiStateVersion: 1, uiStateChars: 100000,
    channelStore: () => ({ current: () => canon }), threadPresence: () => ({ forget: () => {} }),
    columns: () => ({ main: null, side: null }), readModes: () => ({ hiding: () => false, mode: () => "show" }),
    screens: () => ({ screen: () => "main", view: () => state.view }), columnWork: () => ({ side: () => false }),
    messageCache: () => ({ storedExactly: (k, v) => store.set(k, v) }),
    captureScroll: () => ({ pinned: false, anchor: null, top: 0 }), channelContextKey: () => "c1",
    deepLinkFromAddress: () => null, deepLinkReaderMoved: () => false,
    el: () => ({ }), idsOf: () => [], inColumn: (_c, fn) => fn(), listPlaceTop: () => 0,
    loadCanon: () => {}, renderColumns: () => {}, restoreChannelComposer: () => {},
    restoreScroll: () => {}, scheduleBackSync: () => {}, selectedChannelId: () => "c1",
    selection: () => ({ view: "flat", thread: null, threadId: null, origin: "main" }),
    token: () => state.token, tokenFingerprint: () => "f", upsertThreadSummary: () => {},
    viewKey: (view, threadId) => (view === "thread" ? `thread:${threadId}` : view),
    visibleList: () => ({ children: [] }),
    windowStorage: () => ({ getItem: (k) => store.get(k) ?? null, setItem: (k, v) => store.set(k, v), removeItem: (k) => store.delete(k) }),
    deepLinks: () => ({ applied: () => true }), sideColumnUp: () => false,
    documentsQueryValue: () => null, documentsDeepLinkKey: () => "key",
    showView: (name) => { state.view = name; record.push(`show=${name}`); },
    showDocuments: (key) => record.push(`docs=${key}`),
    reopenReadOwed: () => ({
      owe: (after) => { state.owed = { after }; record.push("owe"); },
      take: () => { const owed = state.owed; state.owed = null; return owed; },
      keep: (owed) => { state.owed = owed; record.push("keep"); },
    }),
    replayStarted: () => 7,
    readEnteredChannel: (fresh) => record.push(`read=${fresh}`),
    freshAt: () => state.freshAt,
  });
  owner.reopenSavedView();
  assert.deepStrictEqual(record, ["settle", "show=discord", "owe"],
    "the reopen did not enter and owe its read, in order");
  owner.payReopenRead();
  assert.deepStrictEqual(record.slice(3), ["read=true"], "the owed read was not paid once");
  owner.payReopenRead();
  assert.equal(record.length, 4, "the owed read was paid twice");
});

test("`#624 voice-page-modularity`: the card refresh notes a changed page build once, steps collapsed lines off fields, and re-reads for a landed summary", async () => {
  const { createCardRefresh } = CHANNEL_VIEW;
  const log = [];
  let buildSeen = "";
  const refresh = createCardRefresh({
    notePageBuild: (build) => { const changed = build !== buildSeen; buildSeen = build; return changed; },
    pageBuildChanged: () => log.push("pageBuildChanged"),
    view: () => "discord",
    selectedChannelId: () => 42,
    forgetThreadRead: (channel) => log.push(`forget ${channel}`),
    refreshThreadDirectory: async () => { log.push("refreshThreads"); },
    renderThreadHeading: () => log.push("heading"),
    renderSideColumn: () => log.push("side"),
    selectionView: () => "thread",
    renderReplyLinks: () => log.push("replyLinks"),
    isTextField: (target) => target === "field",
    collapsedCurrent: () => 3,
    collapsedChanged: (n) => { log.push(`collapsed ${n}`); return n; },
    setStatus: (text) => log.push(`status ${text}`),
  });
  refresh.noteServerPageBuild({ page_build: "abc" });
  refresh.noteServerPageBuild({ page_build: "abc" });
  refresh.noteServerPageBuild(null);
  assert.deepStrictEqual(log, ["pageBuildChanged", "pageBuildChanged"], "an unchanged or missing build was drawn, or a changed one was not");
  log.length = 0;
  assert.equal(refresh.collapsedLinesFromKeyboard(1, "field"), false);
  assert.equal(refresh.collapsedLinesFromKeyboard(1, "row"), true);
  assert.deepStrictEqual(log, ["collapsed 4", "status Collapsed messages show 4 lines."]);
  log.length = 0;
  await refresh.summaryWatchFired();
  assert.deepStrictEqual(log, ["forget 42", "refreshThreads", "heading", "side", "replyLinks"]);
});

test("`#624 voice-page-modularity`: the read state's acts — Done copies caught up, the dismissal undone, the backlog armed then cleared — from the module alone", async () => {
  const { createReadActs } = CHANNEL_VIEW;
  const log = [];
  const store = new Set(["a"]);
  const held = { dismissed: new Set(["b"]) };
  const doneArchived = { archived: new Set() };
  let offer = null;
  let armed = false;
  const owner = createReadActs({
    byId: () => ({ children: [] }), leftById: () => ({ children: [] }), inThisColumn: (fn) => fn,
    selection: () => ({ view: "flat", threadId: null, thread: null }), threads: () => [],
    readHiding: () => false, readRunsSuspended: () => false, threading: () => true,
    eachColumnRenderCached: () => {}, openReadRun: () => {}, peelReadRun: () => {}, readRunRows: () => [],
    threadIdOf: () => null, selectionThread: () => null,
    makeDismissalOffer: () => ({ current: () => offer, set: (next) => { offer = next; } }),
    makeInboxLedger: () => ({ leave: () => {} }),
    storeDismissed: () => store, storeChannel: () => "c1", selectedChannelId: () => "c1",
    heldDoneCopies: () => [held], sideShowing: () => false, activeColumn: () => "main",
    sideColumn: () => "side", mainColumn: () => "main", sideLeft: () => false,
    inColumn: (_column, act) => act(), doneState: () => doneArchived,
    cardsWhileDressedAfter: (_up, act) => act(), sideColumnUp: () => false,
    renderCachedTimeline: () => log.push("render"), syncUnreadReplies: () => log.push("counts"),
    renderSideColumn: () => log.push("side"),
    el: () => ({ children: [{ getAttribute: () => "false" }] }),
    idsOf: () => ["a"], readFilterKeeps: () => () => true,
    timelineMessages: () => [{ id: "a" }],
    renderTodoControls: () => log.push("controls"),
    restoreMessages: async (messages) => { log.push(["restore", ...messages]); },
    undoBookmarkBump: async () => { log.push("bump"); },
    listedMessages: () => [{ id: 1 }, { id: 2 }],
    backlogIsArmed: () => armed, armBacklog: () => { armed = true; log.push("arm"); },
    disarmBacklog: () => { armed = false; log.push("disarm"); },
    setStatus: (text) => log.push(text),
    dismissMessages: async (body) => { log.push(["dismiss", body.through, body.limit > 0]); },
    throughBump: () => "bump-of-last",
  });
  // caughtUpDone: the same set back where nothing differs, a new one where it does.
  const copy = new Set(["a"]);
  assert.equal(owner.caughtUpDone(copy, ["a"]), copy, "an unchanged copy was replaced");
  const wide = new Set(["b"]);
  const caught = owner.caughtUpDone(wide, ["a", "b"]);
  assert.notEqual(caught, wide);
  assert.deepStrictEqual([...caught], ["a"], "a copy was not brought into line with the store");
  // followDoneEverywhere: held copies are replaced into line with the store.
  owner.followDoneEverywhere(["a", "b"], "main");
  assert.deepStrictEqual([...held.dismissed], ["a"]);
  assert.equal(owner.rowsMissDone(), false, "rows drawn Done as their copy says counted as missing");
  // undoDismissal: nothing standing, nothing happens; standing, it restores exactly that set.
  await owner.undoDismissal();
  assert.deepStrictEqual(log, []);
  owner.lastDismissal.set({ messages: ["m1", "m2"], bump: null });
  await owner.undoDismissal();
  assert.deepStrictEqual(log, ["controls", ["restore", "m1", "m2"]]);
  assert.equal(owner.lastDismissal.current(), null);
  // clearBacklog: the first tap arms and says the count, the second clears through the newest.
  log.length = 0;
  await owner.clearBacklog();
  assert.deepStrictEqual(log, ["arm", "Tap again to clear 2 — undo will be offered afterwards."]);
  await owner.clearBacklog();
  assert.deepStrictEqual(log.slice(2), ["disarm", ["dismiss", "2", true]]);
});

test("`#624 voice-page-modularity`: one card highlighted — per channel, toggled by a press, put out by Esc — from the module alone", () => {
  const { createLitCards } = CHANNEL_VIEW;
  const el = (attrs = {}, children = []) => {
    const made = { attrs: new Map(Object.entries(attrs)), children, className: "", parentNode: null,
      hasAttribute: (name) => made.attrs.has(name), getAttribute: (name) => (made.attrs.has(name) ? made.attrs.get(name) : null),
      setAttribute: (name, value) => made.attrs.set(name, String(value)), removeAttribute: (name) => made.attrs.delete(name),
      toggleAttribute: (name, force) => { if (force) made.attrs.set(name, ""); else made.attrs.delete(name); return force; },
      getBoundingClientRect: () => ({ top: 10 }) };
    for (const child of children) child.parentNode = made;
    return made;
  };
  const button = el({}, []); button.className = "side-card";
  const cardA = el({ "data-id": "t1", "data-card": "" }, [button]);
  const cardB = el({ "data-id": "t2", "data-card": "" }, []);
  const sideCards = el({}, [cardA, cardB]);
  const threadCard = el({ "data-id": "root1", "data-context-id": "t1" }, []);
  const threadList = el({}, [threadCard]);
  let channel = "c1";
  let cycle = false;
  let cardAShown = true;
  let sideUp = true;
  let listLayout = false;
  let transcripts = false;
  let inSide = true;
  let selection = "flat";
  const owner = createLitCards({
    cardsCycle: () => cycle, selectedChannelId: () => channel,
    leftById: (id) => (id === "side-cards" ? sideCards : id === "thread-list" ? threadList : el({}, [])),
    noteLinkedSelection: () => {}, rowShown: (row) => row !== cardA || cardAShown,
    sidePane: () => ({ scroller: () => ({ scrollTop: 0 }) }), channelPane: () => ({ scroller: () => ({ scrollTop: 0 }) }),
    fitOverscroll: () => {}, bringIntoView: () => {}, noteOverscrollReader: () => {},
    nudge: (scroller, delta) => { scroller.scrollTop += delta; },
    sayRowShortcut: () => {}, openThread: () => "open", openThreadFromList: () => "list",
    selectSideThread: () => "side", markSideFromCards: () => {}, threadListShown: () => false,
    sideShowing: () => false, focusList: () => {}, columnLinksShown: () => false,
    sideMode: () => "list", channelOnScreen: () => true, sideColumnUp: () => sideUp,
    threadListOnScreen: () => listLayout, threadListInSight: () => listLayout && !transcripts,
    transcriptsOpen: () => transcripts,
    inMainColumn: (act) => act(), selectionView: () => selection, pinsOnly: () => false,
    paneFor: () => null, inSide: () => inSide, nodeWithin: () => false, keyRow: () => null, rowInView: () => false,
  });
  assert.equal(owner.litCard(), null, "a card started highlighted");
  owner.toggleLitCard("t1", cardA);
  assert.equal(owner.litCard(), "t1");
  assert.equal(cardA.getAttribute("data-highlighted"), "true", "the pressed card was not drawn lit");
  assert.equal(button.getAttribute("aria-expanded"), "true");
  // `#2283`: the list names the standing highlight, and a search dress that hides the
  // lit card takes the name away again without a repaint (the search pass syncs it).
  assert.equal(sideCards.hasAttribute("data-lit"), true, "the list does not name its lit card");
  cardAShown = false;
  owner.syncLitFlags();
  assert.equal(sideCards.hasAttribute("data-lit"), false, "the list still claims a lit card the search hid");
  cardAShown = true;
  owner.syncLitFlags();
  assert.equal(sideCards.hasAttribute("data-lit"), true, "the list did not name the lit card standing again");
  // Another channel keeps its own highlight, or none.
  channel = "c2";
  assert.equal(owner.litCard(), null, "one channel's highlight showed in another");
  channel = "c1";
  // The same card pressed again puts it out.
  owner.toggleLitCard("t1", cardA);
  assert.equal(owner.litCard(), null, "the highlighted card pressed again stayed lit");
  assert.equal(cardA.hasAttribute("data-highlighted"), false);
  // Esc puts out the highlighted card on screen, and says whether there was one.
  owner.toggleLitCard("t1", cardA);
  assert.equal(owner.putOutLitCard(), true, "Esc found no highlighted card to put out");
  assert.equal(owner.litCard(), null, "Esc left the card lit");
  assert.equal(owner.putOutLitCard(), false, "Esc claimed a card where none was lit");
  // `#3359`: a card the reader can't see takes no Escape. Two columns are the other way
  // round, since Transcripts is on the left and the cards beside it are still theirs; the
  // covered list layout and the one-column Threads list it hides are not.
  owner.toggleLitCard("t1", cardA);
  transcripts = true;
  assert.equal(owner.cardsOnScreen(), sideCards, "Transcripts on the left took the right column's cards away");
  // In sight isn't enough: Escape in the day must go back to the index, not spend
  // itself on the lit card beside it, and the cards' own Escape still puts it out.
  inSide = false;
  assert.equal(owner.putOutLitCard(), false, "a lit card beside a day swallowed the day's Escape");
  assert.equal(owner.litCard(), "t1");
  inSide = true;
  assert.equal(owner.putOutLitCard(), true, "the right column's Escape didn't put its own card out");
  owner.toggleLitCard("t1", cardA);
  listLayout = true;
  assert.equal(owner.cardsOnScreen(), null, "cards under Transcripts still counted as on screen");
  assert.equal(owner.putOutLitCard(), false, "an invisible lit card swallowed the first Escape");
  assert.equal(owner.litCard(), "t1", "the covered card lost its highlight for the way back");
  listLayout = false;
  sideUp = false;
  selection = "threads";
  assert.equal(owner.cardsOnScreen(), null, "the hidden Threads list still counted as on screen");
  assert.equal(owner.putOutLitCard(), false, "a lit card in a hidden list swallowed Escape");
  transcripts = false;
  assert.equal(owner.cardsOnScreen(), threadList);
  assert.equal(owner.putOutLitCard(), false, "the right column's Escape put out the left list's card");
  inSide = false;
  assert.equal(owner.putOutLitCard(), true, "Esc didn't put out the lit card back in sight");
  sideUp = true;
  selection = "flat";
  // In the Threads view's cycle nothing highlights.
  cycle = true;
  owner.toggleLitCard("t2", cardB);
  assert.equal(owner.litCard(), null, "the Threads view highlighted a card");
});

test("`#2812 vibe-talk-thread-card-bound-agent`: the binding marker and the opener's words, from the module alone", () => {
  const { createLitCards } = CHANNEL_VIEW;
  const was = globalThis.document;
  const el = () => {
    const made = { attrs: new Map(), children: [], className: "", textContent: "",
      hasAttribute: (name) => made.attrs.has(name), getAttribute: (name) => (made.attrs.has(name) ? made.attrs.get(name) : null),
      setAttribute: (name, value) => made.attrs.set(name, String(value)),
      append: (...kids) => made.children.push(...kids),
      addEventListener: () => {} };
    return made;
  };
  globalThis.document = { createElement: () => el(), createTextNode: (text) => ({ text }) };
  try {
    const owner = createLitCards({
      cardsCycle: () => false, selectedChannelId: () => "c1", leftById: () => el(),
      noteLinkedSelection: () => {}, rowShown: () => true,
      sidePane: () => ({ scroller: () => ({}) }), channelPane: () => ({ scroller: () => ({}) }),
      fitOverscroll: () => {}, bringIntoView: () => {}, noteOverscrollReader: () => {}, nudge: () => {},
      sayRowShortcut: () => {}, openThread: () => {}, openThreadFromList: () => {},
      selectSideThread: () => {}, markSideFromCards: () => {}, threadListShown: () => false,
      sideShowing: () => false, focusList: () => {}, columnLinksShown: () => false,
      sideMode: () => "list", channelOnScreen: () => true, sideColumnUp: () => true,
      threadListOnScreen: () => false, threadListInSight: () => false, transcriptsOpen: () => false,
      inMainColumn: (act) => act(), selectionView: () => "flat", pinsOnly: () => false,
      paneFor: () => null, inSide: () => false, nodeWithin: () => false, keyRow: () => null, rowInView: () => false,
    });
    const pinned = { agent: "fake-agent", state: "pinned", source: "root", supersededBy: null };
    const marker = owner.bindingMarker("side-card", pinned);
    assert.equal(marker.className, "side-card-binding");
    assert.equal(marker.getAttribute("data-binding-state"), "pinned");
    assert.equal(marker.getAttribute("aria-hidden"), "true");
    assert.equal(marker.getAttribute("title"), "Pinned to @fake-agent when this thread started; live status comes later");
    assert.equal(marker.children[0].className, "side-card-binding-text");
    assert.equal(marker.children[0].textContent, "@fake-agent");
    // Repainting in place keeps the node and its words child; only what changed is written.
    const words = marker.children[0];
    owner.paintBindingMarker(marker, { ...pinned, state: "superseded", supersededBy: "t9" });
    assert.equal(marker.children[0], words);
    assert.equal(marker.getAttribute("data-binding-state"), "superseded");
    assert.equal(words.textContent, "@fake-agent");
    // The opener announces the binding after its counts; unbound, its words are as before.
    const opener = owner.cardOpener("thread-card", "3 replies", "1 unread", () => {}, pinned);
    assert.equal(opener.getAttribute("aria-label"),
      "Open this thread, 3 replies · 1 unread, Pinned to @fake-agent when this thread started; live status comes later");
    const plain = owner.cardOpener("thread-card", "3 replies", "", () => {});
    assert.equal(plain.getAttribute("aria-label"), "Open this thread, 3 replies");
  } finally {
    globalThis.document = was;
  }
});

test("`#624 voice-page-modularity`: the card at the top of a thread — drawn once per signature, folded by a press under its own kept key — from the module alone", () => {
  const { createThreadCardHead } = CHANNEL_VIEW;
  const was = globalThis.document;
  const log = [];
  const el = (attrs = {}, children = []) => {
    const made = { attrs: new Map(Object.entries(attrs)), children, className: "", parentNode: null, style: null,
      hidden: false, scrollTop: 0,
      hasAttribute: (name) => made.attrs.has(name), getAttribute: (name) => (made.attrs.has(name) ? made.attrs.get(name) : null),
      setAttribute: (name, value) => made.attrs.set(name, String(value)), removeAttribute: (name) => made.attrs.delete(name),
      append: (...kids) => made.children.push(...kids), getBoundingClientRect: () => ({ top: 0 }) };
    for (const child of children) child.parentNode = made;
    return made;
  };
  const card = el({ id: "thread-card" }); card.id = "thread-card"; card.style = { values: new Map(), getPropertyValue: (k) => card.style.values.get(k) || "", setProperty: (k, v) => card.style.values.set(k, v), removeProperty: (k) => card.style.values.delete(k) };
  const textButton = el({ id: "thread-card-text" }); textButton.id = "thread-card-text";
  const ageNode = el({ id: "thread-card-age" }); ageNode.id = "thread-card-age";
  const countNode = el({ id: "thread-card-count" }); countNode.id = "thread-card-count";
  countNode.replaceChildren = (...kids) => { countNode.children = kids; };
  const bindingNode = el({ id: "thread-card-binding" }); bindingNode.id = "thread-card-binding"; bindingNode.hidden = true;
  const byId = { "thread-card": card, "thread-card-text": textButton, "thread-card-age": ageNode, "thread-card-count": countNode,
    "thread-card-binding": bindingNode,
    "side-thread-card": el({}), "side-thread-card-text": el({}), "scroll-area": el({}), "side-scroll": el({}) };
  let folded = false;
  const choice = { id: "t1", root: { thread: {} }, at: 1000, started: 900 };
  const tally = { threads: new Map([["t1", { held: 2, unread: 1 }]]), records: new Map(), summaries: new Map(), byRoot: new Map() };
  globalThis.document = { createElement: () => el({}) };
  try {
    const owner = createThreadCardHead({
      makeFoldChoice: () => ({ on: () => folded, keep: (on) => log.push(["keep", on]), set: (on) => { folded = on; }, stored: () => folded }),
      foldKey: "vibe-talk.voice.thread-card-folded",
      leftById: (id) => byId[id] || el({}),
      unansweredRoot: () => false, threadReplyCount: () => 2, exactReplyCount: () => 2,
      cardView: () => ({ text: "About this", mode: "plain", cut: null }),
      briefAge: () => "3h", sideCardReplies: () => "2 replies", sideCardUnread: () => "1 unread",
      cardIsSummarized: () => false, watchPendingSummaries: () => {}, threadHue: () => 25,
      markCardLayout: () => {}, fillCardText: (words, _view, text) => { words.textContent = text; },
      setTextIfChanged: (node, text) => { node.textContent = text; }, fullLocalAt: () => "then",
      cardCountParts: () => ["parts"], paintBindingMarker: (marker, binding) => log.push(["marker", binding.state]),
      scheduleColumnLinks: () => log.push("links"),
      drawnOnPage: () => false, atBottom: () => false, overscrollRoom: () => 0,
      fitOverscroll: () => {}, followFoot: () => {}, sideShowing: () => false,
      toPosition: (area, top) => { area.scrollTop = top; },
      sideThreadChoice: () => null, replyTally: () => tally,
    });
    assert.equal(owner.THREAD_CARD_FOLD_KEY, "vibe-talk.voice.thread-card-folded", "the fold's stored key changed");
    owner.paintThreadCard(card, choice, tally);
    assert.equal(card.getAttribute("data-thread"), "t1");
    assert.deepStrictEqual(log, ["links"]);
    // `#2812`: unbound, the header keeps today's template: no data-binding, marker hidden.
    assert.equal(card.hasAttribute("data-binding"), false);
    assert.equal(bindingNode.hidden, true);
    // Bound: attribute, marker and paint move together; each binding change redraws exactly once.
    owner.paintThreadCard(card, { ...choice, binding: { agent: "fake-agent", state: "pinned", source: "root", supersededBy: null } }, tally);
    assert.equal(card.hasAttribute("data-binding"), true);
    assert.equal(bindingNode.hidden, false);
    owner.paintThreadCard(card, { ...choice, binding: { agent: "fake-agent", state: "superseded", source: "root", supersededBy: "t9" } }, tally);
    owner.paintThreadCard(card, choice, tally);
    assert.equal(card.hasAttribute("data-binding"), false);
    assert.equal(bindingNode.hidden, true);
    assert.deepStrictEqual(log, ["links", ["marker", "pinned"], "links", ["marker", "superseded"], "links", "links"],
      "a binding change drew more or less than once");
    assert.equal(card.style.values.get("--thread-hue"), "25");
    log.length = 0;
    // The same signature draws nothing again.
    owner.paintThreadCard(card, choice, tally);
    assert.deepStrictEqual(log, [], "an unchanged card was drawn again");
    // A press on the card folds it under the kept choice, and the bar says so.
    owner.threadCardPressed(card, { target: textButton });
    assert.deepStrictEqual(log, [["keep", true], "links"]);
    assert.equal(card.hasAttribute("data-folded"), true, "the folded card was not drawn as a bar");
    assert.equal(textButton.getAttribute("aria-expanded"), "false");
    owner.setThreadCardFolded(false);
    assert.equal(card.hasAttribute("data-folded"), false, "the opened card stayed a bar");
  } finally {
    globalThis.document = was;
  }
});

test("`#624 voice-page-modularity`: Main's messages among the cards and their order — kept choices named, rows filtered as Main's are — from the module alone", () => {
  const { createMainCards } = CHANNEL_VIEW;
  const log = [];
  const el = (attrs = {}) => {
    const made = { attrs: new Map(Object.entries(attrs)), children: [], className: "", parentNode: null, hidden: true, title: "",
      hasAttribute: (name) => made.attrs.has(name), getAttribute: (name) => (made.attrs.has(name) ? made.attrs.get(name) : null),
      setAttribute: (name, value) => made.attrs.set(name, String(value)), toggleAttribute: (name, on) => (on ? made.attrs.set(name, "") : made.attrs.delete(name)),
      append: (...kids) => { for (const kid of kids) kid.parentNode = made; },
      insertBefore: (kid) => { kid.parentNode = made; },
      getBoundingClientRect: () => ({ top: 0, bottom: 10 }) };
    return made;
  };
  const mainButton = el(); const orderButton = el();
  let transcripts = false;
  const nodes = { "side-main": mainButton, "side-order": orderButton, "side-order-whole": el(), "side-order-short": el(), "side-scroll": el(),
    "channel-composer": el(), "side-list": el(), "pane-discord": el(), "outgoing-log": el(), "column-reply": el() };
  nodes["channel-composer"].parentNode = nodes["pane-discord"];
  nodes["outgoing-log"].parentNode = nodes["pane-discord"];
  let mainOn = false;
  const kept = new Map();
  const storage = { getItem: (k) => kept.get(k) ?? null, setItem: (k, v) => kept.set(k, v), removeItem: (k) => kept.delete(k) };
  const messages = [
    { id: "m1", thread: null, timestamp: 1 }, { id: "m2", thread: { id: "t-of-m2", is_root: true }, timestamp: 2 }, { id: "m3", thread: null, timestamp: 3 },
  ];
  const owner = createMainCards({
    intoView: (element, block, inline) => { if (typeof element.scrollIntoView === "function") element.scrollIntoView(inline === undefined ? { block } : { block, inline }); },
    makeMainChoice: () => ({ on: () => mainOn, set: (on) => { mainOn = on; }, keep: (on) => log.push(["keep-main", on]), stored: () => mainOn }),
    threadsMainKey: "vibe-talk.voice.threads-main",
    storage: () => storage,
    leftById: (id) => nodes[id] || el(),
    threadListOnScreen: () => true, threadListInSight: () => !transcripts, sideMode: () => "list", threadListShown: () => true,
    forgetCards: () => log.push("forget"), sideColumnUp: () => false,
    keepingCardPlace: (change) => { log.push("keeping"); change(); }, renderSideColumn: () => log.push("side"),
    setStatus: (text) => log.push(text), selectedCardId: () => null,
    paneRowForId: () => null, rowShown: () => false,
    storeChannel: () => "c1", storeMessages: () => messages, storeRemoved: () => new Set(),
    storeDismissed: () => new Set(["m3"]), selectedChannelId: () => "c1",
    inView: () => true, hiddenEmpty: () => false, hidingRead: () => true,
    stillToDo: (message) => message.id !== "m3", sentFromThisPage: () => false,
    whileMainRows: (act) => act(), glom: (rows) => rows, discordNode: () => el(),
    answeredBy: () => null, dressChannelRow: () => {},
  });
  assert.equal(owner.THREADS_MAIN_KEY, "vibe-talk.voice.threads-main", "the Main choice's stored key changed");
  assert.equal(owner.mainRowsOnScreen(), false, "Main's messages started among the cards");
  // Under Hide read, the read main message (m3, Done) is left out; the thread root carded is left out.
  assert.deepStrictEqual(owner.mainRowMessages(new Set(["t-of-m2"])).map((m) => m.id), ["m1"]);
  // Pressing Main channel keeps the choice and offers the cards again.
  owner.setMainRowsShown(true);
  assert.equal(owner.mainRowsOnScreen(), true);
  assert.equal(mainButton.getAttribute("aria-pressed"), "true");
  assert.deepStrictEqual(log, [["keep-main", true], "forget", "keeping"]);
  // The order: the next after the one chosen, kept in the device's storage by its own key.
  const first = owner.threadOrders.current();
  owner.setThreadOrder(owner.nextThreadOrder());
  assert.notEqual(owner.threadOrders.current(), first, "the order chip did not move the order on");
  assert.equal(typeof kept.get("vibe-talk.voice.thread-order"), "string", "the order was not kept under its own key");
  assert.equal(owner.cardOrderOnScreen(), owner.threadOrders.current());
  // `#3359`: Transcripts over the cards changes what the keys reach and where the box
  // stands, not what a redraw draws. Main's rows and the chosen order stay the list's,
  // a and d do nothing, and the box with its receipts is back in the left column until
  // the view goes.
  assert.equal(nodes["channel-composer"].parentNode, nodes["side-list"], "fixture: the box wasn't under the cards");
  transcripts = true;
  owner.placeMainCard();
  assert.deepStrictEqual([nodes["channel-composer"].parentNode, nodes["outgoing-log"].parentNode],
    [nodes["pane-discord"], nodes["pane-discord"]], "the box stayed under covered cards");
  assert.deepStrictEqual([owner.mainRowsOnScreen(), owner.cardOrderOnScreen(), owner.mainRowsFromKeyboard(), owner.orderFromKeyboard()],
    [true, owner.threadOrders.current(), false, false], "a redraw lost Main's rows, or a card key acted unseen");
  assert.equal(mainOn, true, "a covered a changed the kept Main choice");
  transcripts = false;
  owner.placeMainCard();
  assert.equal(nodes["channel-composer"].parentNode, nodes["side-list"], "the box didn't go back under the cards in sight");
  // The place is kept only when the box moves, so placing it where it already stands
  // can't snap cards within the bottom slack to their foot.
  const keptPlaces = log.filter((entry) => entry === "keeping").length;
  owner.placeMainCard();
  owner.placeMainCard();
  assert.equal(log.filter((entry) => entry === "keeping").length, keptPlaces,
    "placing the box where it stands kept a card place anyway");
});

test("`#624 voice-page-modularity`: leaving the thread list and the card place — the held place put back, the cards opened where the reader was — from the module alone", () => {
  const { createCardPlaceActs } = CHANNEL_VIEW;
  const log = [];
  let anchor = { newest: false, id: "t1", offset: 12 };
  let heldPlace = null;
  const owner = createCardPlaceActs({
    inSideColumn: () => false, inMainColumn: (act) => act(),
    listBefore: () => ({ layout: "one", columns: null }), columnsFit: () => false,
    restoreBeforeColumns: () => {}, setLayout: () => {}, chooseOneColumn: (place) => log.push(["choose", place]),
    oneColumnBeforeList: () => "back-place", settleFocus: () => log.push("focus"),
    holdingPendingReply: (act) => { log.push("hold-reply"); try { return act(); } finally { log.push("ask-reply"); } },
    threadSummary: () => null, threadListOnScreen: () => false, cardFlightStart: () => null,
    flyThreadCard: () => {}, leftById: () => ({}),
    postCardShown: () => false, mainFollows: () => false, selectionKey: () => "flat|null",
    takeListPlace: () => heldPlace, setThreadList: (on) => log.push(["list", on]),
    renderMainToggle: () => log.push("main-toggle"), renderOrderToggle: () => log.push("order-toggle"),
    placeMainCard: () => log.push("main-card"), endRepliesWalk: () => log.push("end-walk"),
    placePostCard: () => log.push("post-card"), placeHolds: () => true,
    keepReaderPlace: () => { log.push("keep-place"); return true; },
    scrollToNewest: () => log.push("newest"), showOneColumnLeft: () => log.push("one-left"),
    followIfPinned: () => log.push("pinned"), renderSearchInAll: () => log.push("search"),
    refreshSearchCount: () => log.push("count"),
    makeCardPlaces: () => ({
      anchor: () => anchor,
      place: (place, follow) => { log.push(["place", place && place.id, follow]); return true; },
      keeping: (change) => change(),
    }),
    selectedChannelId: () => "c1", takeListCards: () => log.push("take-cards"),
    closeOverextend: () => log.push("close-room"), setSideListMode: () => log.push("mode-list"),
    whileOpeningCards: (act) => act(), renderSideMode: () => log.push("render-side"),
  });
  // Esc on the list in one column: back to the place it was chosen from, focus settled. A
  // waiting reply is held before anything redraws and asked in the destination (`#3359`
  // review), before the focus settles. Whether that ask runs is the session's
  // count to say — a preliminary return inside an arrival nests there, which
  // the session's own test and the page's arrival test drive for real.
  owner.threadListBack();
  assert.deepStrictEqual(log, ["hold-reply", ["choose", "back-place"], "ask-reply", "focus"]);
  // Leaving with no held place: the list goes, toggles redrawn, no place put back.
  log.length = 0;
  owner.leaveThreadList("one");
  assert.deepStrictEqual(log, [["list", false], "main-toggle", "order-toggle", "main-card", "end-walk", "post-card", "one-left", "search", "count"]);
  // A held place that still holds is put back in Main's column.
  heldPlace = { channel: "c1", view: "main", place: { pinned: false } };
  log.length = 0;
  owner.leaveThreadList("two");
  assert.ok(log.includes("keep-place"), "the held place was not put back");
  assert.ok(!log.includes("end-walk"), "the search walk ended while two columns keep the cards");
  // The card place remembered per channel is where the cards open again.
  log.length = 0;
  owner.rememberCardPlace();
  owner.openSideCards();
  assert.deepStrictEqual(log.slice(-3), ["mode-list", "render-side", ["place", "t1", true]]);
  // The anchor and keeping pass straight to the places owner; opening from the list chooses the thread.
  assert.deepStrictEqual(owner.cardAnchor(), { newest: false, id: "t1", offset: 12 });
  let kept = "";
  owner.keepingCardPlace(() => { kept = "changed"; });
  assert.equal(kept, "changed", "keeping did not run the change through the places owner");
  assert.equal(owner.placeCardAnchor(null), true);
  log.length = 0;
  owner.openThreadFromList("t9", { id: "t9" });
  assert.deepStrictEqual(log, ["hold-reply",
    ["choose", { view: "thread", thread: "t9", summary: { id: "t9" }, origin: "list" }], "ask-reply"],
    "a card's thread didn't hold the reply through its transition and ask in the thread");
});

test("`#624 voice-page-modularity`: the right column's thread — selected, closed, read behind, and answered for — from the module alone", async () => {
  const { createSideThreadActs } = CHANNEL_VIEW;
  const log = [];
  const held = new Map();
  let mode = "list";
  let view = "flat";
  const el = () => ({ hidden: false, parentNode: null, replaceChildren: () => {}, getBoundingClientRect: () => ({ left: 1, top: 2 }) });
  const owner = createSideThreadActs({
    leftById: () => el(),
    makeFlight: () => ({ flyThreadCard: (...args) => log.push(["fly", args[1]]), endCardFlightPart: () => {}, endCardFlight: () => {} }),
    cardRowOnRight: () => null, rowShown: () => false, rowInView: () => false, sidePane: () => null,
    openSideCards: () => log.push("open-cards"), configApplied: () => false,
    guardQuietly: (run) => run, refreshThreadDirectory: async () => { log.push("directory"); },
    noteDeepLinkReaderMove: () => {}, selectedChannelId: () => "c1", columnsShown: () => true,
    threadSummary: () => null, sideThreads: () => held,
    sideMode: () => mode, setSideMode: (next) => { mode = next; }, setSideFromCards: () => {},
    replyDockedAway: () => false, replyDockedInSide: () => false, putDockedReplyAway: () => log.push("dock-away"),
    renderSideMode: () => log.push("side-mode"), inSideColumn: (act) => act(),
    selectionView: () => view, selectionThreadId: () => "t1",
    rowsMissDone: () => false, renderCachedTimeline: () => {},
    changeChannelView: (...args) => { log.push(["change", ...args]); return "opened"; },
    holdingPendingReply: (act) => { log.push("hold-reply"); try { return act(); } finally { log.push("ask-reply"); } },
    endSearchWalk: () => log.push("end-search"), dropReplyArrowTap: () => {}, putRepliesBack: () => {},
    rememberChannelDraft: () => {}, rememberChannelContext: () => {}, bumpLoadGeneration: () => log.push("bump"),
    clearGathered: () => {}, forgetUnpackReads: () => {}, stopUnpackWatch: () => {},
    endRepliesWalk: () => {}, forgetRepliesNote: () => {}, clearSideSearchNote: () => {},
    rememberCardPlace: () => log.push("remember-place"), activeIsSide: () => false,
    resetSideRecords: () => log.push("reset-records"), forgetCards: () => {},
    nameSideRegion: (name) => log.push(["name-region", name]),
    sideColumnUp: () => true, threadListShown: () => false,
    loadSideDiscord: async (options) => { log.push(["load", options]); },
    channelContextKey: () => "ctx", activeColumn: () => "side-col",
    forwardCursor: () => null, sideShowing: () => true,
  });
  // Selecting draws it at once from what is held and remembers it for the channel.
  assert.equal(owner.selectSideThread("t1"), "opened");
  assert.equal(mode, "thread");
  assert.deepStrictEqual(held.get("c1"), { id: "t1", summary: null });
  assert.deepStrictEqual(log.filter((entry) => Array.isArray(entry) && entry[0] === "fly"), [["fly", null]]);
  // The same destination in two columns holds and asks the same way (`#3359` review).
  assert.equal(log[0], "hold-reply", "selecting a side thread redrew before holding the reply");
  assert.equal(log.at(-1), "ask-reply");
  // A read since answers for nothing yet; one sent after, in full, answers for a later refresh.
  assert.equal(owner.answeredSince(5, "poll"), false);
  owner.columnReadsSent.set("side-col", { context: "ctx", read: 9, full: true });
  assert.equal(owner.answeredSince(5, "poll"), true, "a fuller later read did not answer for this one");
  assert.equal(owner.answeredSince(9, "poll"), false, "the same read answered for itself");
  // Reading behind: the thread's read is sent, not the directory's.
  log.length = 0;
  await owner.readSideColumn("poll", null);
  assert.deepStrictEqual(log, [["load", { keepPosition: true, reason: "poll", readAs: "side" }]]);
  // Closing forgets the thread and shows the cards again.
  view = "thread";
  log.length = 0;
  owner.closeSideThread();
  assert.equal(held.has("c1"), false);
  assert.ok(log.includes("open-cards"), "closing did not show the cards");
  assert.equal(log[0], "hold-reply");
  assert.equal(log.at(-1), "ask-reply",
    "closing a side thread didn't ask in the cards that came back");
});

test("`#624 voice-page-modularity`: the cards filtered, their read runs folded, and the links asked after — from the module alone", () => {
  const { createCardRuns } = CHANNEL_VIEW;
  const log = [];
  const el = (attrs = {}, children = []) => {
    const made = { attrs: new Map(Object.entries(attrs)), children, className: "", parentNode: null, hidden: false, textContent: "",
      hasAttribute: (name) => made.attrs.has(name), getAttribute: (name) => (made.attrs.has(name) ? made.attrs.get(name) : null),
      setAttribute: (name, value) => made.attrs.set(name, String(value)), removeAttribute: (name) => made.attrs.delete(name) };
    for (const child of children) child.parentNode = made;
    return made;
  };
  const readCard = el({ "data-card": "", "data-id": "t1", "data-thread-read": "", "data-search": "read one" });
  const freshCard = el({ "data-card": "", "data-id": "t2", "data-search": "fresh two" });
  const list = el({}, [readCard, freshCard]);
  const stateNode = el({});
  let mode = "fold";
  const owner = createCardRuns({
    leftById: (id) => (id === "side-cards" ? list : stateNode),
    noteSuspendedRuns: () => false, unpackOnScreen: () => false, readMode: () => mode,
    readRunsSuspended: () => false, forgetCards: () => {}, renderSideCards: () => {},
    searchOpen: () => false, searchNode: () => null, searchTerms: () => [],
    linkTerms: () => null, threadsWithLinkHits: () => new Set(), threadsWithLinks: () => new Set(),
    rowLinkMatch: () => false, rowHasLink: () => false,
    threadsWithHits: () => null, openedCardGaps: () => null, hidingRead: () => false,
    rowMatches: () => true, markReplyMatch: () => {}, markSearchHits: () => {},
    olderThreadsFailure: () => "", threadListNotice: () => "", allLoaded: () => true,
    setCardsCount: (cards, shown) => log.push(["count", cards, shown]),
    threadListOnScreen: () => false, sayCardCount: () => {}, renderRepliesSearch: () => {},
    drawCardGaps: () => {}, inOpenedGap: () => false,
    selectedChannelId: () => "c1", rowIsRead: () => false,
    readRunPlan: (items) => new Map([[items[0], { role: "head" }], [items[1], { role: "member" }]]),
    readRunLine: (row) => { const line = el({}); line.parentNode = row; ownerLine = line; return line; },
    placeInReadRun: (row, role) => log.push(["place", row.getAttribute("data-id"), role]),
    placeReadRunPeel: (row, count) => log.push(["peel", row.getAttribute("data-id"), count]),
    keepingCardPlace: (change) => change(),
    makeColumnLinksDeps: () => ({
      onTwoColumns: () => false, sideMode: () => "list", mainList: () => null,
      openThread: () => null, activePane: () => null, sidePane: () => ({}),
      litCard: () => null, cardRow: () => null, hue: () => 0,
    }),
  });
  let ownerLine = null;
  // No search, no Hide read: both cards stand, and the count says so.
  owner.filterSideCards();
  assert.deepStrictEqual(log, [["count", 2, 2]]);
  assert.equal(readCard.hidden, false);
  // Under Fold read the run's member is placed behind its head's line.
  log.length = 0;
  owner.foldCardRuns(list);
  assert.deepStrictEqual(log, [["place", "t1", "head"], ["place", "t2", "member"], ["peel", "t1", 2]],
    "the cards' run did not size its peel offer (the run under the peel minimum)");
  // Show read again: no places are given.
  mode = "show";
  owner.foldCardRuns(list);
  assert.deepStrictEqual(log.slice(3), [["place", "t1", null], ["place", "t2", null]]);
  // The list's word over no cards at all.
  assert.equal(owner.sideListState(0, 0, 0), "No threads in this channel yet.");
  assert.equal(owner.sideListState(2, 0, 0), "No threads match that search — all of this channel is loaded.");
});

test("`#624 voice-page-modularity`: the scroll trace's anchor, stored choice and sending, from the module alone", async () => {
  const { createScrollTraceControls } = CHANNEL_VIEW;
  const record = [];
  const row = { id: "r1", getBoundingClientRect: () => ({ top: 130 }) };
  const area = { getBoundingClientRect: () => ({ top: 100 }) };
  const box = { checked: false };
  const controls = createScrollTraceControls({
    scrollAnchor: () => row,
    idsOf: () => ["m9"],
    storedTrace: () => true,
    keepTrace: (on) => record.push(`keep=${on}`),
    el: () => box,
    scrollTrace: () => ({
      start: () => record.push("start"),
      stop: () => record.push("stop"),
      report: () => "{\"v\":1}",
    }),
    api: async (path, options) => record.push(`post ${path} ${options.method}`),
    setStatus: (text) => record.push(text),
  });
  assert.deepStrictEqual(controls.scrollTraceAnchor(area), { id: "m9", offset: 30 });
  assert.equal(controls.storedScrollTrace(), true);
  controls.applyScrollTrace(true);
  await controls.sendScrollTrace();
  assert.deepStrictEqual(record, ["keep=true", "start", "post /api/v1/scroll-trace POST", "Scroll trace sent."]);
  assert.equal(box.checked, true);
});

test("`#624 voice-page-modularity`: putting the list in a read mode — the mode set, kept, and drawn as the route says — from the module alone", async () => {
  const { createReadModeAct } = CHANNEL_VIEW;
  const log = [];
  let mode = "show";
  let hiding = false;
  let threading = true;
  const modes = {
    mode: () => mode, hiding: () => hiding,
    set: (next) => { mode = next; hiding = next === "hide"; log.push(`set ${next}`); },
    keep: () => log.push("keep-mode"),
  };
  const owner = createReadModeAct({
    makeReadModes: () => modes,
    keepingFilterPlace: (change) => change(),
    clearReadRuns: () => log.push("clear-runs"),
    settleUiState: () => log.push("settle"), saveUiState: () => log.push("save-ui"),
    disarmBacklog: () => log.push("disarm"),
    clearLastDismissal: () => log.push("clear-dismissal"),
    clearBacklogCount: () => log.push("clear-count"),
    renderTodoControls: () => log.push("controls"),
    threading: () => threading,
    eachColumnRenderCached: () => log.push("each-column"),
    forgetCards: () => log.push("forget-cards"), sideColumnUp: () => true,
    renderSideColumn: () => log.push("side"),
    loadDiscordEnter: async () => { log.push("load-enter"); },
    applyReadRuns: () => log.push("apply-runs"), renderScrollTools: () => log.push("tools"),
    guardQuietly: (run) => run, requestVisibleSummaries: () => log.push("summaries"),
  });
  // Not a mode at all: nothing happens.
  owner.setReadMode("bogus");
  assert.deepStrictEqual(log, [], "an unknown mode changed something");
  // Asking for Hide folds instead (#1168), and with threads both columns are drawn again.
  owner.setReadMode("hide");
  assert.equal(owner.readModes.mode(), "fold");
  assert.deepStrictEqual(log, ["set fold", "clear-runs", "settle", "save-ui", "keep-mode", "disarm",
    "clear-count", "controls", "each-column", "forget-cards", "side", "summaries"]);
  // Show again, the same route: no dismissal is cleared while hiding never changed.
  log.length = 0;
  owner.setReadMode("show");
  assert.deepStrictEqual(log, ["set show", "clear-runs", "settle", "save-ui", "keep-mode", "disarm",
    "clear-count", "controls", "each-column", "forget-cards", "side", "summaries"],
    "a change that never hid cleared the dismissal, or drew otherwise");
  // Without threads, leaving Hide read clears the dismissal and reads the other route, guarded;
  // and a change that hides nothing new draws the runs instead.
  const log2 = [];
  let mode2 = "hide";
  let hiding2 = true;
  const modes2 = {
    mode: () => mode2, hiding: () => hiding2,
    set: (next) => { mode2 = next; hiding2 = next === "hide"; log2.push(`set ${next}`); },
    keep: () => log2.push("keep-mode"),
  };
  const other = createReadModeAct({
    makeReadModes: () => modes2,
    keepingFilterPlace: (change) => change(),
    clearReadRuns: () => log2.push("clear-runs"),
    settleUiState: () => log2.push("settle"), saveUiState: () => log2.push("save-ui"),
    disarmBacklog: () => log2.push("disarm"),
    clearLastDismissal: () => log2.push("clear-dismissal"),
    clearBacklogCount: () => log2.push("clear-count"),
    renderTodoControls: () => log2.push("controls"),
    threading: () => false,
    eachColumnRenderCached: () => log2.push("each-column"),
    forgetCards: () => log2.push("forget-cards"), sideColumnUp: () => false,
    renderSideColumn: () => log2.push("side"),
    loadDiscordEnter: async () => { log2.push("load-enter"); },
    applyReadRuns: () => log2.push("apply-runs"), renderScrollTools: () => log2.push("tools"),
    guardQuietly: (run) => { log2.push("guarded"); return run; },
    requestVisibleSummaries: () => log2.push("summaries"),
  });
  other.setReadMode("show");
  assert.deepStrictEqual(log2, ["set show", "clear-runs", "settle", "save-ui", "keep-mode", "disarm",
    "clear-dismissal", "clear-count", "controls", "load-enter", "guarded", "summaries"],
    "leaving Hide read without threads did not clear the dismissal, read the other route guarded");
  log2.length = 0;
  other.setReadMode("fold");
  assert.deepStrictEqual(log2, ["set fold", "clear-runs", "settle", "save-ui", "keep-mode", "disarm",
    "clear-count", "controls", "apply-runs", "tools", "summaries"],
    "a change hiding nothing new did not draw the runs");
});

test("`#624` channel rows: the render pass runs its acts in order, held where the scroll owner holds rows", () => {
  const { createChannelRows } = CHANNEL_VIEW;
  const calls = [];
  const row = { getAttribute: () => null };
  const lists = {
    "discord-log": { children: [row] },
    "pinned-log": { children: [] },
    "settings-channel": { value: "c1" },
  };
  const record = (name) => () => calls.push(name);
  const rows = createChannelRows({
    captureCredential: () => () => true,
    byId: (id) => lists[id],
    side: () => false,
    quickReplyHolds: () => false,
    filterChanging: () => false,
    currentFilterHold: () => null,
    holdingRows: (act) => { calls.push("hold"); act(); },
    syncPinnedList: record("pinned"),
    arrangeChannelRows: record("arrange"),
    selectedChannelId: () => "c1",
    answeredBy: () => new Set(),
    noteAuthor: () => false,
    keepSeenAuthors: record("keepSeen"),
    settingsChannelValue: () => "c1",
    renderIdentityList: record("identity"),
    replyTally: () => ({}),
    drawingAll: () => false,
    markListView: record("mark"),
    dressChannelRow: () => calls.push("dress"),
    selectionView: () => "main",
    drawLinkedMark: () => {},
    renderReplyLinks: record("links"),
    renderOutgoingMessages: record("outgoing"),
    renderNoiseCount: () => {},
    applyReadRuns: record("runs"),
    rowsChosen: () => true,
    drawSeams: record("seams"),
    placeBookmarkLine: record("bookmark"),
    paintSideThreadCard: () => {},
    paintThreadCard: () => {},
    leftEl: (id) => lists[id],
    openThreadChoice: () => null,
    paintAllThreadFocus: () => {},
    dressedAfter: () => true,
    dressUnpackedRows: () => {},
    paintReadingCards: () => {},
    mainRowsOnScreen: () => false,
    renderSideCards: () => {},
    replyState: () => ({ docked: null, pending: null }),
    placeInlineReply: () => {},
    reopenPendingReply: () => {},
  });
  rows.renderChannelRows();
  assert.deepStrictEqual(calls, ["hold", "pinned", "arrange", "mark", "dress", "links", "outgoing", "runs", "bookmark"],
    "the render pass did not run held, in its order");
});

test("`#2276` channel rows: with the debug hooks the dress loop is one span, its rows counted and the label measure tallied once", () => {
  const { createChannelRows } = CHANNEL_VIEW;
  const calls = [];
  const rowAt = (n) => ({ n, getAttribute: () => null, classList: { contains: () => false }, querySelectorAll: () => [] });
  const lists = { "discord-log": { children: [rowAt(1), rowAt(2), rowAt(3)] }, "pinned-log": { children: [rowAt(4)] }, "settings-channel": { value: "c1" } };
  const nothing = () => {};
  const rows = createChannelRows({
    captureCredential: () => () => true,
    byId: (id) => lists[id], side: () => true, quickReplyHolds: () => false, filterChanging: () => false, currentFilterHold: () => null,
    holdingRows: (act) => act(), syncPinnedList: nothing, arrangeChannelRows: nothing, selectedChannelId: () => "c1",
    answeredBy: () => new Set(), noteAuthor: () => false, keepSeenAuthors: nothing, settingsChannelValue: () => "c1",
    renderIdentityList: nothing, replyTally: () => ({}), drawingAll: () => false, markListView: nothing,
    dressChannelRow: (row) => calls.push(`dress ${row.n}`), selectionView: () => "main", drawLinkedMark: nothing,
    renderReplyLinks: nothing, renderOutgoingMessages: nothing, renderNoiseCount: nothing, applyReadRuns: nothing,
    rowsChosen: () => true, drawSeams: nothing, placeBookmarkLine: nothing, paintSideThreadCard: nothing, paintThreadCard: nothing,
    leftEl: (id) => lists[id], openThreadChoice: () => null, paintAllThreadFocus: nothing, dressedAfter: () => true,
    dressUnpackedRows: nothing, paintReadingCards: nothing, mainRowsOnScreen: () => false, renderSideCards: nothing,
    replyState: () => ({ docked: null, pending: null }), placeInlineReply: nothing, reopenPendingReply: nothing,
    debugSpan: (name, fn) => { calls.push(`open ${name}`); const answer = fn(); calls.push(`close ${name}`); return answer; },
    debugTally: (name) => ({ run: (fn) => { calls.push(`tally ${name}`); return fn(); }, close: () => calls.push(`close tally ${name}`) }),
    debugNote: (counter, n) => calls.push(`note ${counter} ${n}`),
  });
  rows.renderChannelRows();
  const loop = calls.slice(calls.indexOf("open rows-dress"), calls.indexOf("close rows-dress") + 1);
  assert.deepStrictEqual(loop, [
    "open rows-dress",
    "dress 1", "tally label-measure", "dress 2", "tally label-measure", "dress 3", "tally label-measure", "dress 4", "tally label-measure",
    "close tally label-measure", "note rows 4", "close rows-dress",
  ]);
});

test("`#2259` thread-view parking, forced order: an answer that leaves the first result wholly above the screen parks nothing; a covered one is parked once per search and row", () => {
  // The state the server's answer leaves (`#2259 vibe-talk-thread-search-older-hit-above-reader`), set
  // up directly instead of waited for: a thread's own view under a standing search, the chip panel up,
  // and the answer's older hit placed as the first result ABOVE the screen, the reader's row below it.
  // The count redraw that follows the answer then runs. Before `#2258` it parked that hit through the
  // scroll owner, taking the reader's row down by the hit's height; the parking is for a result the
  // panel covers in part, and nothing else.
  const { createSearchRows } = CHANNEL_VIEW;
  const box = (top, bottom) => ({ top, bottom, left: 0, right: 400, width: 400, height: bottom - top });
  const row = (id, top, bottom) => ({
    id, top, bottom, hidden: false, className: "",
    getAttribute: (name) => (name === "data-search" ? "" : name === "data-id" ? id : null),
    getBoundingClientRect() { return box(this.top, this.bottom); },
  });
  const panel = { hidden: false, bottom: 327, getBoundingClientRect() { return box(240, this.bottom); } };
  const log = { children: [] };
  const nodes = { "search-bucket-row": panel, "discord-log": log };
  const parked = [];
  let open = true;
  let key = "lantern";
  const nothing = () => {};
  const given = {
    byId: (id) => nodes[id], leftById: (id) => nodes[id],
    searchField: { open: () => open, markSoon: nothing, markNow: nothing, query: () => key, links: () => false },
    language: { parsedQueries: new Map(), searchQueryTree: () => null, searchFold: (text) => text },
    threadListOnScreen: () => false, selectionView: () => "thread", searchKey: () => key,
    intoView: (element, block) => parked.push(`${element.id} ${block}`),
    mainColumnRecord: () => ({ searched: null }),
  };
  const deps = new Proxy(given, { get: (target, name) => (name in target ? target[name] : nothing) });
  const rows = createSearchRows(deps);

  // The answer's older hit wholly above the screen (the panel's bottom at 327), the reader's row below it.
  log.children = [row("151", -180, -84), row("201", 323, 403)];
  rows.renderSearchCount(true, false);
  rows.renderSearchCount(true, false);
  assert.deepStrictEqual(parked, [], "a first result wholly above the screen was parked, moving the row being read");

  // A first result the panel covers in part is parked below it, once per search and row: a later pass
  // (the server ask, the answer) after a redraw's restore never parks it again.
  log.children = [row("201", 300, 380), row("204", 388, 468)];
  rows.renderSearchCount(true, false);
  rows.renderSearchCount(true, false);
  assert.deepStrictEqual(parked, ["201 start"], "a covered first result was not parked exactly once");
  // A new search parks its own first result again; a closed search forgets what it parked.
  key = "lantern battery";
  rows.renderSearchCount(true, false);
  assert.deepStrictEqual(parked, ["201 start", "201 start"], "a new search did not park its covered first result");
  open = false;
  rows.renderSearchCount(false, false);
  open = true;
  rows.renderSearchCount(true, false);
  assert.deepStrictEqual(parked, ["201 start", "201 start", "201 start"], "a reopened search did not park its covered first result");
});

test("`#2346 vibe-talk-search-landed-reader-follows-foot`: a search that leaves the list too short to scroll to the reader's place holds the nearest hit there with room, not a clamped nudge", () => {
  const { createFilterPlace, freshFilterState } = CHANNEL_VIEW;
  // The reader mid-list reads row 12; the key's search hides it and keeps row 14, 58 px below it.
  // The shortened list can scroll only 51 px, and the placement asks for more than that.
  const run = ({ typed }) => {
    const record = freshFilterState();
    const calls = [];
    const area = {
      _top: 429, scrollHeight: 694, clientHeight: 643,
      get scrollTop() { return this._top; },
      // The browser's clamp: a list scrolls no further than its foot.
      set scrollTop(value) { this._top = Math.max(0, Math.min(value, this.scrollHeight - this.clientHeight)); },
    };
    const makeRow = (id, top) => ({
      id, parentNode: null, className: "", hidden: false,
      getAttribute: (name) => (name === "data-search" ? "" : name === "data-ids" ? id : name === "data-id" ? id : null),
      hasAttribute: () => false,
      getBoundingClientRect() { return { top: this.at - area.scrollTop, bottom: this.at - area.scrollTop + 50 }; },
      at: top,
    });
    const read = makeRow("12", 429 + 140);
    const hit = makeRow("14", 429 + 198);
    const list = { children: [read, hit] };
    read.parentNode = list; hit.parentNode = list;
    const pane = { marks: new Map(), context: () => "main", head: () => 100, foot: () => 800 };
    const owner = createFilterPlace({
      el: () => area,
      activeFilter: () => record,
      activeColumn: () => "main",
      columnSide: () => false,
      searchWordsTyped: () => typed,
      mainColumn: () => "main", sideColumn: () => "side",
      inColumn: (_c, act) => act(),
      eachColumn: (act) => act(),
      screen: () => "main", view: () => "discord",
      renderOlderControl: () => {}, dismissStatus: () => {},
      filterPlace: () => "main",
      pinsView: () => ({ only: false }),
      visibleList: () => list,
      listEmptied: () => false,
      atBottom: () => false,
      quickReplyHolds: () => false,
      endSearchWalks: () => {},
      scrollToNewest: () => calls.push("newest"),
      nudge: (target, delta) => { calls.push(`nudge ${delta}`); target.scrollTop += delta; },
      toPosition: (target, top) => { calls.push(`to ${top}`); target.scrollTop = top; },
      holdRowAt: (target, row, delta) => { calls.push(`hold ${row.id} ${delta}`); target.scrollHeight = Math.max(target.scrollHeight, target.scrollTop + delta + target.clientHeight); target.scrollTop += delta; },
      renderJumpNewest: () => {},
      guardQuietly: (fn) => fn,
      setStatus: () => {},
      sidePane: () => pane, channelPane: () => pane,
      markOf: () => null, markedRow: () => null, rowInView: () => false,
      takeRow: () => {}, rowOf: (_p, r) => r, paneRows: () => [],
      releaseRow: () => {}, rowTimeTabStop: () => {}, drawSelection: () => {},
      hidingRead: () => false, threading: () => true,
      timelineRows: () => ({ messages: [] }),
      olderPages: () => ({ moreAbove: false, cursor: null }),
      loadOlder: () => null, walkCursorOwed: () => false,
      channelContextKey: () => "ctx",
      scrollAnchor: () => null,
      listPlaceTop: () => 100,
      floatingClearance: () => 100,
      messageTop: (placed) => placed.getBoundingClientRect().top,
      rowMessages: () => [],
      clearEntryLanding: () => {},
      sideShowing: () => false,
    });
    const readTop = read.getBoundingClientRect().top;
    // The key's change: the reader's row goes, the list shrinks above the hit (rows 1-11 hidden).
    owner.keepingFilterPlace(() => {
      read.className = "search-hidden";
      read.hidden = true;
      // The hit's place in the shortened list: keeping it where row 12 stood would need scrollTop
      // 149, and the list can scroll only 51.
      hit.at = 289;
      area.scrollTop = area.scrollTop; // the browser re-clamps to the shortened list
    });
    return { calls, readTop, hitTop: hit.getBoundingClientRect().top, hold: record.hold };
  };
  const searched = run({ typed: true });
  assert.deepStrictEqual(searched.calls.filter((c) => !c.startsWith("to ")).map((c) => c.split(" ")[0]), ["hold"],
    `the search's placement was not held with room: ${JSON.stringify(searched.calls)}`);
  assert.ok(Math.abs(searched.hitTop - searched.readTop) <= 0.5,
    `the nearest hit stands at ${searched.hitTop}, not where the reader's row stood (${searched.readTop})`);
  assert.ok(searched.hold !== null, "the filter's hold went, so a keeper may follow the foot");
  // Without words in the search (another filter), the nudge stays as it was.
  const other = run({ typed: false });
  assert.deepStrictEqual(other.calls.map((c) => c.split(" ")[0]), ["nudge"], `another filter's placement changed: ${JSON.stringify(other.calls)}`);
});

test("`#2385` S-t1: the layout goes out before the bodies' read and prices each box in one held change, from the module alone", async () => {
  const { createPendingReplies } = CHANNEL_VIEW;
  const { layoutReplyPx } = await moduleForTests("src/core/channels/index.ts");
  /** A stand-in element enough for the boxes: attributes, children, a style, a height. */
  class El {
    constructor(tag, height = 0) {
      Object.assign(this, { tagName: tag.toUpperCase(), className: "", textContent: "", hidden: false, children: [], style: {}, attrs: new Map(), fixed: height });
    }
    setAttribute(name, value) { this.attrs.set(name, String(value)); }
    getAttribute(name) { return this.attrs.has(name) ? this.attrs.get(name) : null; }
    removeAttribute(name) { this.attrs.delete(name); }
    append(...kids) { this.children.push(...kids); }
    replaceChildren(...kids) { this.children = [...kids]; }
    getBoundingClientRect() {
      const own = parseFloat(this.style.height || "") || this.fixed;
      const kids = this.children.reduce((sum, kid) => sum + kid.getBoundingClientRect().height, 0);
      return { height: Math.max(own, kids, parseFloat(this.style.minHeight || "") || 0), top: 0, bottom: 0 };
    }
  }
  const was = globalThis.document;
  globalThis.document = { createElement: (tag) => new El(tag) };
  try {
    const reply = new El("li", 70);
    reply.setAttribute("data-id", "r1");
    const log = new El("ol");
    log.append(reply);
    const box = new El("div");
    const area = { scrollHeight: 1000, clientHeight: 800, scrollTop: 200 };
    const calls = [];
    let owed = false;
    let missing = 0;
    let answer = null;
    let held = new Set(["r1"]);
    const owner = createPendingReplies({
      el: (id) => (id === "pending-replies" ? box : id === "discord-log" ? log : null),
      enabled: () => true,
      openThread: () => "T",
      missingReplies: () => missing,
      readComing: () => owed,
      oweRead: () => { calls.push("owe"); owed = true; },
      readThread: () => calls.push("read"),
      isThreadRoot: () => false,
      readLayout: (id) => { calls.push(`layout:${id}`); return new Promise((done) => { answer = done; }); },
      heldIds: () => held,
      preservingScroll: (mutate) => { calls.push("held"); mutate(); },
      scroller: () => area,
      keepColumn: (act) => () => { calls.push("column"); act(); },
    });
    const items = () => box.children.find((kid) => kid.className.includes("pending-replies-list"))?.children || [];
    const heights = () => items().map((item) => parseFloat(item.style.height));
    const flush = () => new Promise((done) => setTimeout(done, 0));

    // The late count: the layout is asked BEFORE the read that brings the bodies, and the boxes stand
    // at the count's price meanwhile.
    missing = 3;
    owner.sync({ read: true });
    assert.deepStrictEqual(calls, ["owe", "layout:T", "read"]);
    assert.deepStrictEqual(heights(), [70, 70, 70]);
    // The layout lands: each box priced from its own entry, in one held change, in the asking column.
    const entry = (id, length, flags = {}) => ({ id, length_utf16: length, lines: 1, flags: { attachments: false, long: false, ...flags } });
    const entries = [entry("r1", 10), entry("r2", 12), entry("r3", 200), entry("r4", 2000, { long: true })];
    answer({ entries });
    await flush();
    assert.deepStrictEqual(calls.slice(3), ["column", "held"]);
    assert.deepStrictEqual(heights(), entries.slice(1).map((one) => layoutReplyPx(one, 70)));
    assert.deepStrictEqual(items().map((item) => Number(item.getAttribute("data-px"))), heights());
    assert.ok(String(box.getAttribute("data-priced")).startsWith("layout:"));
    // A sync with nothing new keeps the priced boxes, asks nothing again and holds nothing.
    owner.sync();
    assert.equal(calls.length, 5);
    assert.deepStrictEqual(heights(), entries.slice(1).map((one) => layoutReplyPx(one, 70)));
    // A short answer (`#2846`): the read landed with the shortfall still standing and no read
    // owed — the boxes stay, priced as they stand, until the bodies land or the count goes.
    owed = false;
    owner.sync();
    assert.deepStrictEqual(heights(), entries.slice(1).map((one) => layoutReplyPx(one, 70)),
      "a short answer cleared the boxes holding the reader's place");
    // The short answer's root count regresses with it (the copy had not caught up with the
    // bodies its layout priced): the store now reports nothing missing, yet no priced body
    // has landed — the layout's unheld entries keep the boxes standing.
    missing = 0;
    owner.sync();
    assert.deepStrictEqual(heights(), entries.slice(1).map((one) => layoutReplyPx(one, 70)),
      "a regressed count cleared boxes whose bodies never landed");
    missing = 3;
    owed = true;

    // The bodies land: the boxes go, and a layout answered after that prices nothing.
    held = new Set(["r1", "r2", "r3", "r4"]);
    missing = 0;
    owed = false;
    owner.sync();
    assert.equal(items().length, 0);
    missing = 2;
    owed = true;
    owner.sync();
    assert.equal(calls[calls.length - 1], "layout:T", "a new shortfall asks again");
    missing = 0;
    owed = false;
    owner.sync();
    const before = calls.length;
    answer({ entries: [...entries, entry("r5", 30), entry("r6", 30)] });
    await flush();
    assert.deepStrictEqual(calls.slice(before), ["column"], "a layout landing with no boxes standing priced them");

    // A layout that knows more replies after the rows than the count: a box for each it lists.
    held = new Set(["r1"]);
    missing = 3;
    owed = true;
    owner.sync();
    assert.equal(items().length, 5, "the layout's five replies after r1, not the count's three");

    // A box set that comes out shorter, at the foot (nothing below the viewport): held as tall as
    // the scroll position needs, so the list is never clamped up under the reader; the hold goes
    // with the boxes.
    const foot = new El("div");
    let footAnswer = null;
    const short = createPendingReplies({
      el: (id) => (id === "pending-replies" ? foot : id === "discord-log" ? log : null),
      enabled: () => true,
      openThread: () => "T",
      missingReplies: () => 3,
      readComing: () => true,
      oweRead: () => {},
      readThread: () => {},
      isThreadRoot: () => false,
      readLayout: () => new Promise((done) => { footAnswer = done; }),
      heldIds: () => new Set(["r1", "r3"]),
      preservingScroll: (mutate) => mutate(),
      scroller: () => ({ scrollHeight: 1000, clientHeight: 800, scrollTop: 200 }),
    });
    short.sync();
    const listOf = (el) => el.children.find((kid) => kid.className.includes("pending-replies-list"))?.children || [];
    assert.equal(listOf(foot).length, 3);
    // r2 lands above the rows (no box below for it); r4 after them; one more the copy has not read.
    footAnswer({ entries: [entry("r1", 10), entry("r2", 10), entry("r3", 10), entry("r4", 2000, { long: true })] });
    await flush();
    assert.deepStrictEqual(listOf(foot).map((item) => parseFloat(item.style.height)), [layoutReplyPx(entry("r4", 2000, { long: true }), 70), 70]);
    assert.equal(foot.style.minHeight, "210px", "the shorter box set was let clamp the list under the reader");
  } finally {
    globalThis.document = was;
  }
});

test("`#2425 vibe-talk-search-date-filter`: the dates a query's text stands on, as the calendar owns them, from the module alone", () => {
  const { dateTokens, standingDates, datesWords } = CHANNEL_VIEW;
  const today = { year: 2026, month: 11, day: 27 };
  // The language's own reading of a value, as the page hands it in (searchDateValue's shape).
  const dateValue = (value, now) => {
    const absolute = /^(\d{4})-(\d{1,2})-(\d{1,2})$/.exec(value);
    if (absolute) return { year: Number(absolute[1]), month: Number(absolute[2]), day: Number(absolute[3]) };
    const back = /^(\d{1,5})d$/i.exec(value);
    if (back && now) {
      const at = new Date(Date.UTC(now.year, now.month - 1, now.day - Number(back[1])));
      return { year: at.getUTCFullYear(), month: at.getUTCMonth() + 1, day: at.getUTCDate() };
    }
    return null;
  };
  const text = "deploy after:2026-11-01 \"after:2026-01-01 inside\" -after:2026-11-02 a OR before:2026-11-03 after:7d before:2026-11-25";
  const tokens = dateTokens(text);
  assert.deepStrictEqual(tokens.map((t) => [t.field, t.value, t.owned]), [
    ["after", "2026-11-01", true],
    ["after", "2026-11-02", false],
    ["before", "2026-11-03", false],
    ["after", "7d", true],
    ["before", "2026-11-25", true],
  ], "a quoted phrase, a negated date and a date beside OR are not the calendar's");
  assert.equal(text.slice(tokens[0].start, tokens[0].end), "after:2026-11-01");
  const standing = standingDates(text, today, dateValue);
  assert.deepStrictEqual(standing.after, { year: 2026, month: 11, day: 20 }, "the latest owned after: holds");
  assert.equal(standing.afterValue, "7d");
  assert.deepStrictEqual(standing.before, { year: 2026, month: 11, day: 25 });
  assert.equal(standing.tokens.length, 3);
  assert.equal(datesWords(standing, today), "Nov 20 – Nov 24", "Between names its last day inclusively");
  assert.equal(datesWords(standingDates("after:7d", today, dateValue), today), "last 7 days");
  assert.equal(datesWords(standingDates("after:0d", today, dateValue), today), "today");
  assert.equal(datesWords(standingDates("after:2025-12-30", today, dateValue), today), "since Dec 30, 2025");
  assert.equal(datesWords(standingDates("before:2026-11-01", today, dateValue), today, true), "before Nov 1, 2026");
  assert.equal(datesWords(standingDates("after:x after:", today, dateValue), today), null, "no valid date is any time");
  // A field before a quote takes the phrase as its value, as the language reads it.
  assert.deepStrictEqual(dateTokens("after:\"2026-11-20\" x").map((t) => [t.value, t.owned]), [["2026-11-20", true]]);
});

/** `#2545`: a scroll keeper over a fake list whose input events a test fires by hand: `fire(type,
 * target, key)` on the list (keys on the document, where the keeper hears them), `settle()` for the
 * document's `scrollend` of the list. `fakeArea()` makes another list, for a column swap. `shared`
 * (another keeper's `{ doc, documentListeners }`) puts this one on the same document: a second column. */
function handKeeper(shared = null) {
  const { createScrollKeeping } = CHANNEL_VIEW;
  const listeners = {};
  const documentListeners = shared ? shared.documentListeners : {};
  let top = 300;
  const row = (id, at) => ({ id, parentNode: {}, getAttribute: () => null, getBoundingClientRect: () => ({ top: at, bottom: at + 40 }) });
  const rows = [row("a", -80), row("b", -40), row("c", 0), row("d", 40)];
  const log = { id: "discord-log", children: rows };
  const doc = shared ? shared.doc : {
    body: { tagName: "BODY" }, documentElement: { tagName: "HTML" },
    addEventListener: (type, fn) => { (documentListeners[type] ||= []).push(fn); },
    removeEventListener: (type, fn) => { documentListeners[type] = (documentListeners[type] || []).filter((one) => one !== fn); },
  };
  let area = null;
  const fakeArea = (own) => {
    const made = {
      getBoundingClientRect: () => ({ top: 0 }), scrollHeight: 2000, clientHeight: 700, ownerDocument: doc,
      addEventListener: (type, fn) => { (own[type] ||= []).push(fn); },
    };
    let at = 300;
    Object.defineProperty(made, "scrollTop", { get: () => (made === area ? top : at), set: (value) => { if (made === area) top = value; else at = value; } });
    return made;
  };
  area = fakeArea(listeners);
  const chip = { hidden: true, getBoundingClientRect: () => ({ top: 0 }) };
  const els = { "discord-log": log, "pinned-log": { id: "pinned-log", children: [] }, "scroll-area": area, "load-older": chip, transcript: { children: [] } };
  const keep = createScrollKeeping({
    el: (id) => els[id], onMain: () => true, currentView: () => "discord", channelView: () => "main", pinnedOnly: () => false,
    heldFilterRow: () => null, searchWalk: () => null, atBottom: () => false,
    scrollToNewest: () => {}, renderJumpNewest: () => {}, setJumpNewest: () => {},
  });
  const fire = (type, target = area, key = "PageDown") => {
    const event = { type, target, key };
    for (const fn of (type === "keydown" ? documentListeners[type] : listeners[type]) || []) fn(event);
  };
  const settle = () => { for (const fn of documentListeners.scrollend || []) fn({ type: "scrollend", target: area }); };
  return { keep, area, rows, listeners, documentListeners, doc, els, fakeArea, fire, settle, top: () => top };
}

/** `#2545`: a stand-in frame clock for the keeper's frame loops: `frame()` runs one rendering frame. */
function frameClock() {
  const real = globalThis.requestAnimationFrame;
  const had = Object.prototype.hasOwnProperty.call(globalThis, "requestAnimationFrame");
  let queue = [];
  globalThis.requestAnimationFrame = (fn) => { queue.push(fn); return queue.length; };
  return {
    frame: () => { const due = queue; queue = []; for (const fn of due) fn(0); },
    restore: () => { if (had) globalThis.requestAnimationFrame = real; else delete globalThis.requestAnimationFrame; },
  };
}

test("`#2545 scrollkeep-own-write-window`: the keeper's own write is never the reader's input, however late its scroll event arrives; a scroll after the reader's hand still is", () => {
  // A busy device can deliver the scroll event of the keeper's own write more than a second
  // after the write. Whose scroll it was is decided by whether the reader's hand came first (a
  // wheel, a touch drag, a scroll key, a press on the scrollbar), never by how long ago the
  // keeper wrote: a late echo of a page write must not move the reader's input stamp.
  const { keep, area, listeners, fire, top } = handKeeper();
  const realNow = Date.now;
  let now = realNow.call(Date);
  Date.now = () => now;
  try {
    const mark = keep.captureScroll();
    assert.ok(listeners.scroll && listeners.scroll.length > 0, "the keeper watches the list's scroll");
    const before = keep.inputStamp();
    keep.nudge(area, 120);
    assert.equal(top(), 420, "the keeper wrote the list's place");
    now += 1500;
    fire("scroll");
    assert.equal(keep.inputStamp(), before, "the late scroll event of the keeper's own write counted as the reader's input");
    assert.equal(keep.userMovedSince(mark), false, "the page's own write read as the reader moving since the mark");
    // A tap opens no hand: a touch that scrolled nothing leaves the page's next write the page's.
    fire("touchstart");
    const tapped = keep.inputStamp();
    keep.nudge(area, 30);
    now += 1500;
    fire("scroll");
    assert.equal(keep.inputStamp(), tapped, "the page's write after a tap counted as the reader's scroll");
    // A wheel that moved nothing (at the list's end) gives way to the keeper's next write.
    fire("wheel");
    const wheeled = keep.inputStamp();
    now += 5;
    keep.nudge(area, 30);
    now += 1500;
    fire("scroll");
    assert.equal(keep.inputStamp(), wheeled, "the page's write after a wheel that scrolled nothing counted as the reader's");
    // The positive half: the reader's hand, then the scroll it makes, is the reader, however soon after a write.
    keep.nudge(area, 40);
    now += 10;
    fire("wheel");
    area.scrollTop = top() + 25;
    fire("scroll");
    assert.ok(keep.inputStamp() > wheeled, "a scroll after the reader's wheel did not count as the reader's");
    assert.equal(keep.userMovedSince(mark), true);
  } finally {
    Date.now = realNow;
  }
});

test("`#2506 right-thread-loses-place-on-left-scroll`: the reader's input on one list is not input on another; a list the keeper never watched has not moved", () => {
  // Two columns are two lists. The filter place asks, for the column it puts back, whether the reader
  // moved THAT list since its anchor was taken: a wheel on the left list during a search must not read
  // as the reader moving the thread on the right, which the clear then left at its top.
  const { keep, area, els, fakeArea, fire } = handKeeper();
  const realNow = Date.now;
  let now = realNow.call(Date);
  Date.now = () => now;
  try {
    const sideListeners = {};
    const side = fakeArea(sideListeners);
    const fireSide = (type) => { for (const fn of sideListeners[type] || []) fn({ type, target: side }); };
    // The keeper watches each list it works in: the right one inside `inColumn(side)` (its `el` then
    // names the right list), then the left one again.
    els["scroll-area"] = side;
    keep.captureScroll();
    els["scroll-area"] = area;
    keep.captureScroll();
    assert.ok((sideListeners.wheel || []).length > 0, "the keeper did not watch the right list once it worked there");
    // The anchor's mark, as the filter place takes it: the page-wide stamp alone.
    const mark = { inputAt: keep.inputStamp() };
    now += 20;
    fire("wheel");
    assert.equal(keep.userMovedSince(mark), true, "the page-wide question no longer counts a wheel on the left list");
    assert.equal(keep.userMovedSinceIn(null, mark), true, "with no list named, any list's input counts");
    assert.equal(keep.userMovedSinceIn(area, mark), true, "a wheel on the left list did not move the left list");
    assert.equal(keep.userMovedSinceIn(side, mark), false, "a wheel on the left list read as the reader moving the right one");
    // A list the keeper never watched (never worked in) has no input of the reader's: it has not moved.
    const unwatched = fakeArea({});
    assert.equal(keep.userMovedSinceIn(unwatched, mark), false, "a list never watched read as moved by input on another");
    // The reader's own hand on the right list is theirs there, and the left list's answer stands.
    now += 20;
    fireSide("wheel");
    assert.equal(keep.userMovedSinceIn(side, mark), true, "a wheel on the right list did not move the right list");
    const later = { inputAt: keep.inputStamp() };
    assert.equal(keep.userMovedSinceIn(area, later), false, "a wheel on the right list read as the reader moving the left one");
    assert.equal(keep.userMovedSinceIn(side, {}), false, "a mark with no stamp read as moved");
  } finally {
    Date.now = realNow;
  }
});

test("`#2545`: a touch drag, a scroll key and a press on the scrollbar are the reader's hand, a tap, a press on a row or a key typed in a field is not; a fling's momentum holds through a page write until its scroll settles, the write's own echo never does", () => {
  const { keep, area, rows, listeners, documentListeners, fire, settle } = handKeeper();
  const realNow = Date.now;
  let now = realNow.call(Date);
  Date.now = () => now;
  const hadWindow = Object.prototype.hasOwnProperty.call(globalThis, "window");
  const realWindow = globalThis.window;
  try {
    keep.captureScroll();
    for (const type of ["scroll", "wheel", "touchstart", "touchmove", "pointerdown"]) {
      assert.ok(listeners[type] && listeners[type].length > 0, `the keeper does not watch the list's ${type}`);
    }
    assert.ok(documentListeners.keydown && documentListeners.keydown.length > 0, "the keeper does not hear keys on the document");
    // The keeper writes, then the input, then a scroll soon after the write that moves the list on
    // from where the write put it (not the write's own echo): whether that scroll counted as the
    // reader's (beyond any stamp the input gave itself). Then the gesture settles.
    const scrollCounted = (input) => {
      keep.nudge(area, 10);
      now += 10;
      input();
      const given = keep.inputStamp();
      now += 10;
      area.scrollTop += 12;
      fire("scroll");
      const counted = keep.inputStamp() > given;
      settle();
      return counted;
    };
    for (const [what, input] of [
      ["touch drag", () => { fire("touchstart"); fire("touchmove"); }],
      ["scroll key", () => fire("keydown")],
      ["press on the scrollbar", () => fire("pointerdown")],
    ]) assert.ok(scrollCounted(input), `a scroll after the reader's ${what} did not count as the reader's`);
    for (const [what, input] of [
      ["tap", () => fire("touchstart")],
      ["press on a row", () => fire("pointerdown", rows[2])],
      ["scroll key typed in a field", () => fire("keydown", { tagName: "INPUT" })],
      ["key that scrolls nothing", () => fire("keydown", area, "ArrowLeft")],
    ]) assert.ok(!scrollCounted(input), `the page's scroll after a ${what} counted as the reader's`);
    // Where the browser reports a scroll settling, a fling under way is still the reader's through a
    // page write, but the write's own echo is not. A starved device reports the fling's end late:
    // the keeper writes twice in the meantime, and neither echo is the reader's.
    globalThis.window = { onscrollend: null };
    fire("touchstart");
    fire("touchmove");
    now += 10;
    area.scrollTop += 30;
    fire("scroll");
    const flung = keep.inputStamp();
    keep.nudge(area, 20);
    now += 10;
    fire("scroll");
    assert.equal(keep.inputStamp(), flung, "the keeper's own write's echo counted as the reader's, mid-fling");
    now += 10;
    area.scrollTop += 25;
    fire("scroll");
    const momentum = keep.inputStamp();
    assert.ok(momentum > flung, "the fling's momentum after a page write stopped counting as the reader's");
    now += 10;
    keep.nudge(area, -15);
    now += 300;
    fire("scroll");
    assert.equal(keep.inputStamp(), momentum, "a later write's echo, before the fling's late end, counted as the reader's");
    settle();
    const settled = keep.inputStamp();
    keep.nudge(area, 20);
    now += 1500;
    fire("scroll");
    assert.equal(keep.inputStamp(), settled, "the page's write after the fling settled counted as the reader's");
    // A wheel at the list's end scrolls nothing: it gives way to the page's write there too.
    fire("wheel");
    const wheeled = keep.inputStamp();
    keep.nudge(area, 20);
    now += 10;
    fire("scroll");
    assert.equal(keep.inputStamp(), wheeled, "the page's write after a wheel that scrolled nothing counted as the reader's");
    // A scroll the page hands the browser (into view, a glide) takes the list over: the fling it
    // interrupts is over, and none of that scroll is the reader's, however late the settling.
    fire("touchstart");
    fire("touchmove");
    now += 10;
    area.scrollTop += 30;
    fire("scroll");
    keep.intoView({ scrollIntoView: () => { area.scrollTop += 200; } }, "center");
    const glided = keep.inputStamp();
    now += 10;
    fire("scroll");
    now += 10;
    area.scrollTop += 40;
    fire("scroll");
    assert.equal(keep.inputStamp(), glided, "the page's scroll into view counted as the reader's fling");
  } finally {
    Date.now = realNow;
    if (hadWindow) globalThis.window = realWindow;
    else delete globalThis.window;
  }
});

test("`#3322`: a keeper correction deferred through a fling clamps at the end the reader reached, and invents no room", () => {
  const { keep, area, rows, fire, settle, top } = handKeeper();
  keep.captureScroll();
  fire("touchstart");
  fire("touchmove");
  area.scrollTop += 30;
  fire("scroll");
  // Content above the anchor grows by far more than the list can still scroll.
  // The correction waits for momentum, while the reader reaches the foot.
  keep.holdRowAt(area, rows[2], 7452);
  area.scrollTop = area.scrollHeight - area.clientHeight;
  fire("scroll");
  settle();
  assert.equal(top(), area.scrollHeight - area.clientHeight,
    "the deferred correction scrolled the reader past the rows");
  assert.equal(keep.footRoom(area), 0, "the deferred correction invented room past the foot");
  // A deferred correction that still fits is not dropped.
  area.scrollTop = 300;
  fire("touchstart");
  fire("touchmove");
  area.scrollTop = 330;
  fire("scroll");
  keep.holdRowAt(area, rows[2], 100);
  area.scrollTop = 500;
  fire("scroll");
  settle();
  assert.equal(top(), 600, "a deferred correction within the list was dropped");
});

test("`#3359` review: a deliberate restore ends a standing fling before it measures, and nothing queued lands after it", () => {
  const { keep, area, rows, fire, settle, top } = handKeeper();
  // The anchor's box moves with the scroll, as a drawn row's does, so a
  // correction flushed before the restore is measured is one the
  // restore already accounts for.
  rows[2].getBoundingClientRect = () => ({ top: 300 - area.scrollTop, bottom: 340 - area.scrollTop });
  const mark = { ...keep.captureScroll(), inputAt: undefined, composerTop: null };
  fire("touchstart");
  fire("touchmove");
  area.scrollTop = 500;
  fire("scroll");
  // A redraw's correction waits for the momentum, as `#3302` has it.
  keep.holdRowAt(area, rows[2], 100);
  assert.equal(top(), 500, "fixture: the correction wasn't queued through the fling");
  // The reader's own way back doesn't wait: whoever asked is about to
  // read where the reader is, so the queued correction lands first and
  // this write stands at the mark at once.
  assert.equal(keep.restoreScroll(mark, { deliberate: true }), true);
  assert.equal(top(), 300, "the deliberate restore queued behind the fling, or measured before its correction");
  settle();
  assert.equal(top(), 300, "a correction queued through the fling landed after the deliberate restore");
});

/** `#2545`: run `body` against a fresh keeper with no `scrollend` (Safari before 26.2), a frame clock and a held clock. */
function withNoScrollEnd(body) {
  const kept = handKeeper();
  const realNow = Date.now;
  const now = { at: realNow.call(Date) };
  Date.now = () => now.at;
  const hadWindow = Object.prototype.hasOwnProperty.call(globalThis, "window");
  const realWindow = globalThis.window;
  if (hadWindow) globalThis.window = {};
  const clock = frameClock();
  try {
    kept.keep.captureScroll();
    body({ ...kept, now, frame: clock.frame });
  } finally {
    clock.restore();
    Date.now = realNow;
    if (hadWindow) globalThis.window = realWindow;
  }
}

test("`#2545 no-scrollend fling`: with no scrollend, a reader's fling with a keeper write in it stays the reader's: the write's echo is not theirs, the momentum after it is, in every frame it moves", () => {
  withNoScrollEnd(({ keep, area, fire, now, frame }) => {
    fire("touchstart");
    fire("touchmove");
    now.at += 10;
    area.scrollTop += 30;
    fire("scroll");
    frame();
    const flung = keep.inputStamp();
    keep.nudge(area, 20);
    now.at += 10;
    fire("scroll");
    assert.equal(keep.inputStamp(), flung, "the keeper's own write's echo counted as the reader's");
    frame();
    now.at += 10;
    area.scrollTop += 25;
    fire("scroll");
    assert.ok(keep.inputStamp() > flung, "with no scrollend, the fling's momentum after a page write stopped counting as the reader's");
    for (let i = 0; i < 12; i += 1) {
      frame();
      now.at += 16;
      const was = keep.inputStamp();
      area.scrollTop += 4;
      fire("scroll");
      assert.ok(keep.inputStamp() > was, `the fling's scroll in its frame ${i + 1} stopped counting as the reader's`);
    }
  });
});

test("`#2545 no-scrollend pause`: with no scrollend, a gesture that has stood still three frames is over: a later scroll the page causes is not the reader's, after a fling and after a wheel that scrolled nothing", () => {
  withNoScrollEnd(({ keep, area, fire, now, frame }) => {
    fire("touchstart");
    fire("touchmove");
    now.at += 10;
    area.scrollTop += 30;
    fire("scroll");
    frame();
    frame();
    frame();
    const rested = keep.inputStamp();
    now.at += 10;
    area.scrollTop += 100;
    fire("scroll");
    assert.equal(keep.inputStamp(), rested, "a page scroll after the reader's gesture had stood still counted as the reader's");
    fire("wheel");
    const wheeled = keep.inputStamp();
    frame();
    frame();
    frame();
    now.at += 10;
    area.scrollTop += 50;
    fire("scroll");
    assert.equal(keep.inputStamp(), wheeled, "a page scroll after a wheel that scrolled nothing, and a pause, counted as the reader's");
  });
});

test("`#2545 keys-on-body`: a scroll key with focus on the body (a click on blank page or a header) is the reader's hand; Space on a focused header button is not", () => {
  withNoScrollEnd(({ keep, area, doc, fire, now, frame }) => {
    fire("keydown", doc.body, "PageDown");
    const keyed = keep.inputStamp();
    now.at += 10;
    area.scrollTop += 600;
    fire("scroll");
    assert.ok(keep.inputStamp() > keyed, "PageDown with focus on the body did not count as the reader's");
    frame();
    frame();
    frame();
    fire("keydown", { tagName: "BUTTON" }, " ");
    const pressed = keep.inputStamp();
    now.at += 10;
    area.scrollTop += 30;
    fire("scroll");
    assert.equal(keep.inputStamp(), pressed, "a key on a header button counted as the reader scrolling the list");
  });
});

test("`#2545 two-columns`: with focus on the body, a scroll key reaches every column's keeper, but it is the reader's input only on the list it scrolls: the other column records none, and its hand ends after the quiet frames", () => {
  withNoScrollEnd(({ keep, area, doc, documentListeners, fire, now, frame }) => {
    const right = handKeeper({ doc, documentListeners });
    right.keep.captureScroll();
    assert.equal((documentListeners.keydown || []).length, 2, "each column's keeper hears keys on the one document");
    const leftWas = keep.inputStamp();
    const rightWas = right.keep.inputStamp();
    fire("keydown", doc.body, "PageDown");
    now.at += 10;
    area.scrollTop += 600;
    fire("scroll");
    assert.ok(keep.inputStamp() > leftWas, "PageDown with focus on the body did not count as the reader's on the list it scrolled");
    assert.equal(right.keep.inputStamp(), rightWas,
      "PageDown with focus on the body, which scrolled only the left list, stamped the reader's input on the right column's keeper");
    frame();
    frame();
    frame();
    now.at += 10;
    right.area.scrollTop += 80;
    right.fire("scroll");
    assert.equal(right.keep.inputStamp(), rightWas, "the right column's hand outlived the quiet frames: a page scroll there counted as the reader's");
  });
});

test("`#2545 key-then-write`: a keeper write between a scroll key with focus on the body and the scroll it causes does not take that scroll from the reader", () => {
  withNoScrollEnd(({ keep, area, doc, fire, now }) => {
    fire("keydown", doc.body, "PageDown");
    const mark = keep.captureScroll();
    keep.nudge(area, 20);
    now.at += 10;
    area.scrollTop += 600;
    fire("scroll");
    assert.ok(keep.userMovedSince(mark), "a keeper write before the key's scroll arrived made that scroll the page's");
  });
});

test("`#2545 rearm-listeners`: when the watch moves to another list (a column swap), the document keeps one keydown and one scrollend listener of the keeper's", () => {
  withNoScrollEnd(({ keep, els, fakeArea, documentListeners }) => {
    assert.equal((documentListeners.keydown || []).length, 1, "the keeper does not hear keys on the document");
    els["scroll-area"] = fakeArea({});
    keep.captureScroll();
    assert.equal((documentListeners.keydown || []).length, 1, "a column swap left the old keydown listener on the document");
    assert.equal((documentListeners.scrollend || []).length, 1, "a column swap left the old scrollend listener on the document");
  });
});

test("`#2564 read-start-follow-half-pixel-margin`: a hold at the list's foot lands within half a pixel, though scrollHeight rounds a fractional height, and its room goes at the reader's next scroll", () => {
  // Chromium reports scrollHeight as the content's height rounded to a whole pixel, rounds a scrollTop write to
  // the nearest pixel and stops it at scrollHeight - clientHeight. The 0.8 px the read start walk caught on a
  // starved desk: the reader at the foot (718), the read's row opening 40.8125 px above theirs while the list as a
  // whole had grown only 40.0625 px (what changes below it not yet laid out). Room sized from the rounded height
  // (0.8125 px) left the foot at 758, and the reader's row 0.8125 px off.
  const { createScrollKeeping } = CHANNEL_VIEW;
  const clientHeight = 750;
  let content = 1467.5;
  let shift = 0;
  let top = 718;
  const listeners = {};
  const log = { id: "discord-log", style: { paddingBottom: "" }, children: [] };
  const height = () => content + (parseFloat(log.style.paddingBottom) || 0);
  const area = { getBoundingClientRect: () => ({ top: 0 }), clientHeight, contains: (el) => el === log,
    addEventListener: (type, fn) => { (listeners[type] ||= []).push(fn); } };
  Object.defineProperty(area, "scrollHeight", { get: () => Math.round(height()) });
  Object.defineProperty(area, "scrollTop", {
    get: () => top,
    set: (value) => { top = Math.min(Math.max(Math.round(value), 0), Math.round(height()) - clientHeight); },
  });
  const row = (id, at) => ({ id, parentNode: log, getAttribute: () => null,
    getBoundingClientRect: () => { const y = at + shift - (top - 718); return { top: y, bottom: y + 40 }; } });
  log.children.push(row("a", -80), row("b", -40), row("c", 0), row("d", 40));
  const reading = log.children[2];
  const chip = { hidden: true, getBoundingClientRect: () => ({ top: 0 }) };
  const els = { "discord-log": log, "pinned-log": { id: "pinned-log", children: [] }, "scroll-area": area, "load-older": chip, transcript: { children: [] } };
  const keep = createScrollKeeping({
    el: (id) => els[id], onMain: () => true, currentView: () => "discord", channelView: () => "main", pinnedOnly: () => false,
    heldFilterRow: () => null, searchWalk: () => null, atBottom: () => false,
    scrollToNewest: () => {}, renderJumpNewest: () => {}, setJumpNewest: () => {},
  });
  keep.captureScroll();
  assert.equal(area.scrollTop, area.scrollHeight - clientHeight, "the reader is not at the foot to begin with");
  keep.holdingRows(() => { shift = 40.8125; content += 40.0625; });
  const off = reading.getBoundingClientRect().top;
  assert.ok(Math.abs(off) <= 0.5, `a hold at the foot left the reader's row ${off.toFixed(4)} px off (limit 0.5): its room was sized from the rounded scrollHeight`);
  const room = keep.footRoom(area);
  assert.ok(room > 0 && room <= 2, `the hold's room past the foot is ${room} px, not a pixel or two`);
  // `#2076`: the reader's own next scroll takes the room back; `#2285`: and no floor stays behind.
  for (const fn of listeners.wheel || []) fn({ type: "wheel", target: area });
  area.scrollTop -= 100;
  for (const fn of listeners.scroll || []) fn({ type: "scroll", target: area });
  assert.equal(keep.footRoom(area), 0, "the reader's next scroll left the hold's room past the foot");
  assert.equal(log.style.paddingBottom, "", "the list kept the hold's padding after the reader's scroll");
  assert.equal(keep.holdsRoom(area), false, "a room or floor stayed under the list after the reader's scroll");
});

test("`#2884 vibe-talk-scheduled-send-and-drafts-list`: a Drafts list row names the draft's place, its words on one line and its age, with an accessible name of all three", () => {
  const { draftPlace, draftsListRows, draftsListIdentity } = CHANNEL_VIEW;
  const held = new Map([["c1\nroot", "The root of the thread, long enough to be cut where the row says it"], ["c1\nm1", "a question"]]);
  const describe = {
    channelLabel: (channel) => ({ c1: "lead team", c2: "build noise" })[channel] || "",
    words: (draft) => ({ composer: "  box\nwords  ", reply: "reply words", quick: "quick words" })[draft.kind],
    heldStart: (channel, id) => held.get(`${channel}\n${id}`) || "",
  };
  assert.equal(draftPlace({ kind: "composer", key: '["c2",null]', channel: "c2" }, describe), "#build noise");
  assert.equal(draftPlace({ kind: "composer", key: '["c1","root"]', channel: "c1" }, describe),
    "#lead team · in thread “The root of the thread, long enough to be cut w…”", "a thread's start is not named and cut at 48 characters");
  assert.equal(draftPlace({ kind: "composer", key: '["c2","t9"]', channel: "c2" }, describe), "#build noise · in a thread");
  assert.equal(draftPlace({ kind: "reply", key: "m1", channel: "c1" }, describe), "#lead team · reply to “a question”");
  assert.equal(draftPlace({ kind: "reply", key: "m8", channel: "c2" }, describe), "#build noise · reply");
  assert.equal(draftPlace({ kind: "quick", key: "c1\nm1\nthe quoted words", channel: "c1" }, describe), "#lead team · quoting “the quoted words”");
  assert.equal(draftPlace({ kind: "composer", key: '["c9",null]', channel: "c9" }, describe), "#c9", "an unknown channel is not named by its id");

  const [box, reply] = draftsListRows([
    { kind: "composer", key: '["c2",null]', channel: "c2", at: Date.now() - 5 * 60_000 },
    { kind: "reply", key: "m8", channel: "c2", at: 0 },
  ], describe);
  assert.equal(box.words, "box words", "the words are not put on one line");
  assert.equal(box.age, "5m");
  assert.equal(box.label, "Draft in #build noise, 5m ago, box words");
  assert.equal(reply.age, "", "a draft with no time written says an age");
  assert.equal(reply.label, "Draft in #build noise · reply, reply words");
  assert.equal(draftsListIdentity(reply.draft), "reply\nm8");
});

test("`#2862 vibe-talk-windowed-lists-setting`: a seam is counted from as far out as Message loading says, and from Balanced's 600 px when nothing says", async () => {
  const { createIslandView, GAP_FILL_MARGIN_PX } = await moduleForTests("src/view/channel/islandview.ts");
  const key = "a|b";
  // One seam, standing `below` px under the bottom of an 800 px band; its fills are held off (a search's
  // filter stands) so only the count, which reads the margin the same way the fill does, is asked.
  const asked = (margin, below) => {
    const counted = [];
    const seam = { hasAttribute: (name) => name === "data-island-gap", getAttribute: () => key,
      getBoundingClientRect: () => ({ top: 800 + below, bottom: 820 + below }) };
    const islands = createIslandView({
      list: () => ({ children: [seam] }),
      area: () => ({ clientHeight: 800, getBoundingClientRect: () => ({ top: 0 }) }),
      canon: () => ({ views: new Map([["flat", { gaps: [{ olderId: "a", newerId: "b", count: null }] }]]) }),
      viewKey: () => "flat",
      view: () => "flat",
      budget: () => ({ newestRows: 200, islandRows: 200 }),
      filtering: () => true,
      measureBetween: (older, newer) => { counted.push(`${older}|${newer}`); return new Promise(() => {}); },
      ...(margin === undefined ? {} : { fillMarginPx: () => margin }),
    });
    islands.onScroll();
    return counted.length;
  };
  assert.equal(GAP_FILL_MARGIN_PX, 600);
  // Nothing said, or something unusable: Balanced's margin.
  for (const margin of [undefined, null, -5, Number.NaN]) {
    assert.equal(asked(margin, 400), 1, `${margin}: a seam 400 px out was not counted`);
    assert.equal(asked(margin, 700), 0, `${margin}: a seam 700 px out was counted`);
  }
  // Lazy's 200 px waits for the seam to come near; Eager's 1600 px reaches well past Balanced's.
  assert.deepStrictEqual([asked(200, 150), asked(200, 400)], [1, 0], "Lazy's margin was not the one read");
  assert.deepStrictEqual([asked(1600, 1500), asked(1600, 1700)], [1, 0], "Eager's margin was not the one read");
});

// `#2426` R5b HEIGHT seam behaviour (`islandview.ts` on its own): the blank stands at min(actual,
// one medium message) (`#2867`); a count landing changes its words only; an exact 0 closes its gap
// inside the reader's hold; a copy's 0 says no number. Stand-in list, rows and seams with fixed
// boxes (every row 120 px, so the medium message is 120), as the other view suites stand pages in.
const ISLAND_T0 = Date.parse("2026-11-01T00:00:00Z");
const islandMessage = (i) => ({ id: String(1000 + i), timestamp: new Date(ISLAND_T0 + i * 60000).toISOString(), content: `m${i}` });

/** A stand-in element: attributes, children, a box, and the few calls islandview makes. */
function islandElement(tag) {
  const attributes = new Map();
  const node = {
    tagName: tag.toUpperCase(),
    className: "",
    textContent: "",
    type: "",
    style: {},
    children: [],
    parentNode: null,
    listeners: [],
    setAttribute: (name, value) => attributes.set(name, String(value)),
    getAttribute: (name) => (attributes.has(name) ? attributes.get(name) : null),
    hasAttribute: (name) => attributes.has(name),
    addEventListener: (kind, fn) => node.listeners.push([kind, fn]),
    append: (child) => { child.parentNode = node; node.children.push(child); },
    insertBefore: (child, before) => {
      if (child.parentNode) child.parentNode.children.splice(child.parentNode.children.indexOf(child), 1);
      const at = before ? node.children.indexOf(before) : -1;
      child.parentNode = node;
      if (at < 0) node.children.push(child);
      else node.children.splice(at, 0, child);
    },
    remove: () => {
      if (!node.parentNode) return;
      node.parentNode.children.splice(node.parentNode.children.indexOf(node), 1);
      node.parentNode = null;
    },
    getBoundingClientRect: () => ({ top: 100, bottom: 220, height: 120 }),
  };
  Object.defineProperty(node, "firstElementChild", { get: () => node.children[0] || null });
  Object.defineProperty(node, "nextElementSibling", {
    get: () => (node.parentNode ? node.parentNode.children[node.parentNode.children.indexOf(node) + 1] || null : null),
  });
  return node;
}

/** One view's page: 20 rows drawn with `gaps` in Main's cover, the hold and the saves counted. */
async function makeIslandPage(gaps, measureAnswer, over = () => ({})) {
  const { createIslandView } = await moduleForTests("src/view/channel/islandview.ts");
  const priorDocument = globalThis.document;
  globalThis.document = { createElement: islandElement };
  const shown = [...Array.from({ length: 10 }, (_, i) => islandMessage(i)), ...Array.from({ length: 10 }, (_, i) => islandMessage(500 + i))];
  const list = islandElement("ol");
  for (const one of shown) {
    const row = islandElement("li");
    row.setAttribute("data-id", one.id);
    list.append(row);
  }
  const cover = { floor: null, more: false, gaps };
  const state = { holds: 0, inHold: false, saves: 0, asked: [] };
  const seamsNow = () => list.children.filter((node) => node.hasAttribute("data-island-gap"));
  const view = createIslandView({
    list: () => list,
    area: () => ({ clientHeight: 800, getBoundingClientRect: () => ({ top: 0, bottom: 800 }) }),
    canon: () => ({ views: new Map([["main", cover]]), messages: [] }),
    viewKey: () => "main",
    view: () => "main",
    shown: () => shown,
    readingRow: () => list.children[0],
    idsOf: (row) => (row.getAttribute("data-id") ? [row.getAttribute("data-id")] : []),
    pinned: () => new Set(),
    searchOpen: () => false,
    budget: () => ({ newestRows: 150, islandRows: 150 }),
    holding: (change) => {
      state.holds += 1;
      state.inHold = true;
      try { change(); } finally { state.inHold = false; }
    },
    redraw: () => {},
    readAround: async () => null,
    measureBetween: async (olderId, newerId, basePx, capPx) => {
      state.asked.push(`${olderId}|${newerId}|${basePx}|${capPx}`);
      return measureAnswer;
    },
    foldAround: () => [],
    forget: () => {},
    trimTop: () => {},
    save: () => { state.saves += 1; },
    now: () => 0,
    ...over(state),
  });
  const restore = () => { globalThis.document = priorDocument; };
  return { view, list, cover, state, seamsNow, restore };
}

const islandFlush = () => new Promise((resolve) => setTimeout(resolve, 0));
const islandGapAt = (older, newer, count, heightPx) => ({
  olderId: String(1000 + older), olderMs: ISLAND_T0 + older * 60000, newerId: String(1000 + newer), newerMs: ISLAND_T0 + newer * 60000, count, heightPx,
});

test("`#2426` R5b HEIGHT: a seam stands at min(actual height, one medium message), at the chunk when never measured", async () => {
  for (const [heightPx, want] of [[null, 120], [29910, 120], [84, 84], [121, 120]]) {
    const page = await makeIslandPage([islandGapAt(9, 500, 490, heightPx)], null);
    try {
      page.view.placeGaps();
      const [seam] = page.seamsNow();
      assert.ok(seam, "the seam stands");
      assert.equal(seam.getAttribute("data-gap-blank"), String(want), `heightPx ${heightPx}`);
      assert.equal(seam.style.height, `${want}px`, `heightPx ${heightPx}`);
      assert.equal(seam.className, "island-gap");
      assert.equal(seam.firstElementChild.className, "read-run island-gap-line", "the same control: the box is its look");
    } finally { page.restore(); }
  }
});

test("`#2426` R5b HEIGHT: a count landing after the box is drawn changes its words only, never its height", async () => {
  const page = await makeIslandPage([islandGapAt(9, 500, null, null)], { count: 42, exact: true, heightPx: null, capped: true });
  try {
    page.view.placeGaps();
    const [seam] = page.seamsNow();
    assert.equal(seam.firstElementChild.textContent, "Messages not loaded");
    assert.equal(seam.style.height, "120px", "drawn at the chunk before any count");
    await islandFlush();
    assert.deepStrictEqual(page.state.asked, ["1009|1500|120|120"], "asked once, priced at the medium");
    assert.equal(seam.firstElementChild.textContent, "42 messages not loaded");
    assert.equal(seam.getAttribute("data-gap-count"), "42");
    assert.equal(seam.style.height, "120px", "the same height with its count");
    assert.equal(seam.getAttribute("data-gap-blank"), "120");
    assert.equal(page.state.holds, 1, "the words changed inside one hold of the reader's row");
  } finally { page.restore(); }
});

test("`#2426` R5b (liaison 1373): an exact 0 closes the gap inside the hold; its seam goes and the copy is saved", async () => {
  const page = await makeIslandPage([islandGapAt(9, 500, null, null)], { count: 0, exact: true, heightPx: 0, capped: false });
  try {
    const removed = [];
    page.view.placeGaps();
    const [seam] = page.seamsNow();
    const remove = seam.remove;
    seam.remove = () => { removed.push(page.state.inHold); remove(); };
    await islandFlush();
    assert.equal(page.seamsNow().length, 0, "the seam went");
    assert.equal(page.list.children.length, 20, "the rows stay");
    assert.deepStrictEqual(removed, [true], "removed inside the hold of the reader's row");
    assert.equal(page.cover.gaps, undefined, "the gap is no more: the edges are adjacent");
    assert.equal(page.state.saves, 1, "the channel's copy is saved without it");
    page.view.placeGaps();
    assert.equal(page.seamsNow().length, 0, "it does not come back on the next draw");
  } finally { page.restore(); }
});

test("`#2426` R5b (liaison 1373): a copy's 0 that may hold fewer keeps the seam with no number", async () => {
  const page = await makeIslandPage([islandGapAt(9, 500, null, null)], { count: 0, exact: false, heightPx: 0, capped: false });
  try {
    page.view.placeGaps();
    await islandFlush();
    const [seam] = page.seamsNow();
    assert.ok(seam, "the seam stands: the stretch may hold what the copy lacks");
    assert.equal(seam.firstElementChild.textContent, "Messages not loaded", "never \"0+ messages\"");
    assert.equal(seam.getAttribute("data-gap-count"), "", "no number said, so the jump counts it open");
    assert.equal(page.cover.gaps[0].count, 0, "the copy's 0 is kept as the gap's count");
    assert.equal(seam.getAttribute("data-gap-blank"), "48", "priced at nothing: the tap-target floor");
    assert.equal(page.state.saves, 0, "nothing closed, nothing saved");
  } finally { page.restore(); }
});

test("`#3469 system-messages-page`: a forgotten layout, fill and measure land nothing, and a fill doesn't unlock its replacement", async () => {
  // Three generation guards the toggle added and nothing staged. Each owner
  // drops its records whole on the toggle while a read is still on the wire,
  // and the same thread or gap can be asked for again in the new state beside
  // it, so the old answer has somewhere plausible to land.
  const { createPendingReplies } = CHANNEL_VIEW;
  const was = globalThis.document;
  class El {
    constructor(tag, height = 0) {
      Object.assign(this, { tagName: tag.toUpperCase(), className: "", textContent: "", hidden: false, children: [], style: {}, attrs: new Map(), fixed: height });
    }
    setAttribute(name, value) { this.attrs.set(name, String(value)); }
    getAttribute(name) { return this.attrs.has(name) ? this.attrs.get(name) : null; }
    removeAttribute(name) { this.attrs.delete(name); }
    append(...kids) { this.children.push(...kids); }
    replaceChildren(...kids) { this.children = [...kids]; }
    getBoundingClientRect() { return { height: parseFloat(this.style.height || "") || this.fixed, top: 0, bottom: 0 }; }
  }
  globalThis.document = { createElement: (tag) => new El(tag) };
  const flush = () => new Promise((done) => setTimeout(done, 0));
  try {
    const reply = new El("li", 70);
    reply.setAttribute("data-id", "r1");
    const log = new El("ol");
    log.append(reply);
    const box = new El("div");
    const layouts = [];
    const owner = createPendingReplies({
      el: (id) => (id === "pending-replies" ? box : id === "discord-log" ? log : null),
      enabled: () => true,
      openThread: () => "T",
      missingReplies: () => 2,
      readComing: () => true,
      oweRead: () => {},
      readThread: () => {},
      isThreadRoot: () => false,
      readLayout: () => new Promise((done) => layouts.push(done)),
      heldIds: () => new Set(["r1"]),
      preservingScroll: (mutate) => mutate(),
      scroller: () => ({ scrollHeight: 1000, clientHeight: 800, scrollTop: 0 }),
    });
    const entry = (id, length) => ({ id, length_utf16: length, lines: 1, flags: { attachments: false, long: false } });
    const heights = () => (box.children.find((kid) => kid.className.includes("pending-replies-list"))?.children || [])
      .map((item) => parseFloat(item.style.height));
    owner.sync();
    assert.equal(layouts.length, 1, "fixture: no layout was asked");
    owner.forget();
    owner.sync();
    assert.equal(layouts.length, 2, "fixture: the new state's boxes asked no layout");
    const standing = heights();
    // The shown layout knew a long reply the hidden thread doesn't hold.
    layouts[0]({ entries: [entry("r1", 10), entry("r2", 4000), entry("r3", 4000)] });
    await flush();
    assert.deepStrictEqual(heights(), standing,
      "a forgotten layout priced the new state's boxes");
    assert.equal(box.getAttribute("data-priced"), "count",
      "a forgotten layout marked the boxes priced");
    layouts[1]({ entries: [entry("r1", 10), entry("r2", 12), entry("r3", 12)] });
    await flush();
    assert.ok(String(box.getAttribute("data-priced")).startsWith("layout:"),
      "the standing layout never priced its boxes");
  } finally { globalThis.document = was; }

  // The island measure, held on the wire and then put back from the counts:
  // both paths carry the generation, the queued microtask included.
  let answerMeasure;
  const measured = await makeIslandPage([islandGapAt(9, 500, null, null)],
    new Promise((done) => { answerMeasure = done; }));
  try {
    measured.view.placeGaps();
    await islandFlush();
    assert.equal(measured.state.asked.length, 1, "fixture: no measure was asked");
    measured.view.forget();
    answerMeasure({ count: 42, exact: true, heightPx: null, capped: true });
    await islandFlush();
    assert.equal(measured.cover.gaps[0].count, null,
      "a forgotten measure counted a gap from covers nobody holds");
    assert.equal(measured.state.holds, 0, "a forgotten measure redrew its seam");
  } finally { measured.restore(); }

  // And the measure put back from the counts, outside the pass that found it:
  // the toggle lands in the same task, before that microtask runs.
  const queued = await makeIslandPage([islandGapAt(9, 500, null, null)],
    { count: 42, exact: true, heightPx: null, capped: true });
  try {
    queued.view.placeGaps();
    await islandFlush();
    assert.equal(queued.cover.gaps[0].count, 42, "fixture: the measure never landed");
    // The gap stands unmeasured again, as a redraw over a fresh cover leaves it.
    queued.cover.gaps = [islandGapAt(9, 500, null, null)];
    queued.view.onScroll();
    queued.view.forget();
    await islandFlush();
    assert.equal(queued.cover.gaps[0].count, null,
      "a queued measure put its count back behind the toggle");
  } finally { queued.restore(); }

  // The fill: the replacement starts for the same gap, so the old fill's
  // `finally` clearing `filling` would let a third scroll start another.
  const fills = [];
  const folded = [];
  const page = await makeIslandPage([islandGapAt(9, 500, 490, 120)], null, () => ({
    readAround: () => new Promise((done) => fills.push(done)),
    foldAround: (payload) => { folded.push(payload); return []; },
  }));
  try {
    page.view.placeGaps();
    page.view.onScroll();
    assert.equal(fills.length, 1, "fixture: no fill was asked");
    page.view.forget();
    page.view.placeGaps();
    page.view.onScroll();
    assert.equal(fills.length, 2, "fixture: the replacement fill didn't start");
    fills[0]({ around: { held: true, more_above: true, more_below: true }, messages: [] });
    await islandFlush();
    assert.deepStrictEqual(folded, [], "a forgotten fill folded its rows over the reset");
    page.view.onScroll();
    assert.equal(fills.length, 2,
      "a forgotten fill unlocked its replacement, and a scroll started a third");
    fills[1]({ around: { held: true, more_above: true, more_below: true }, messages: [] });
    await islandFlush();
    assert.equal(folded.length, 1, "the standing fill never landed");
  } finally { page.restore(); }
});

test("`#3469 system-messages-page`: a forgotten thread directory and thread walk land nothing and keep their replacements locked", async () => {
  // The other two guards, in the owner with no module test of its own: the
  // directory's generation and the thread list's walk back. Both reads go
  // through the central client, so a request the toggle overtook is asked
  // again unflagged from a cursor the toggle dropped — landing it would fold
  // a delta over covers nobody holds, and its `finally` would clear the mark
  // the replacement is running under. The replacements stay on the wire here,
  // since the lock is what the guard has to prove.
  const { createThreadList } = CHANNEL_VIEW;
  const flush = () => new Promise((done) => setTimeout(done, 0));
  const harness = () => {
    const fetches = [];
    const folded = [];
    const known = {
      selectedChannelId: () => "c1",
      threading: () => true,
      currentCanon: () => ({ scope: null, channel: "c1", views: new Map(), messages: [] }),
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
      byId: () => null,
      leftById: () => null,
    };
    // Everything else this owner can reach is a render or a save, and neither
    // read under test gets far enough to want one.
    const deps = new Proxy(known, {
      get: (target, name) => (name in target ? target[name] : () => undefined),
    });
    return { owner: createThreadList(deps), fetches, folded };
  };

  const directory = harness();
  void directory.owner.refreshThreadDirectory();
  await flush();
  assert.equal(directory.fetches.length, 1, "fixture: no directory read went out");
  directory.owner.forgetReadState();
  void directory.owner.refreshThreadDirectory();
  await flush();
  assert.equal(directory.fetches.length, 2, "fixture: the replacement directory didn't start");
  directory.fetches[0].resolve({ threads: [{ id: "weekly" }], messages: [], has_more: true, next_before: "shown" });
  await flush();
  assert.deepStrictEqual(directory.folded, [], "a forgotten directory folded over the reset");
  void directory.owner.refreshThreadDirectory();
  await flush();
  assert.equal(directory.fetches.length, 2,
    "a forgotten directory cleared its replacement's mark, and a third read went out");

  // A failure gets no retry either, once its generation has ended: the second
  // read would be spent for nobody.
  const failed = harness();
  void failed.owner.refreshThreadDirectory();
  await flush();
  failed.owner.forgetReadState();
  failed.fetches[0].reject(new Error("blip"));
  await flush();
  assert.equal(failed.fetches.length, 1, "a forgotten directory retried its blip");

  const walk = harness();
  void walk.owner.loadOlderThreads();
  await flush();
  assert.equal(walk.fetches.length, 1, "fixture: no thread walk went out");
  walk.owner.forgetReadState();
  void walk.owner.loadOlderThreads();
  await flush();
  assert.equal(walk.fetches.length, 2, "fixture: the replacement walk didn't start");
  walk.fetches[0].resolve({ threads: [{ id: "weekly" }], messages: [], has_more: true, next_before: "shown" });
  await flush();
  assert.deepStrictEqual(walk.folded, [], "a forgotten thread walk folded over the reset");
  assert.equal(walk.fetches.length, 2, "a forgotten walk went on to its older page");
  void walk.owner.loadOlderThreads();
  await flush();
  assert.equal(walk.fetches.length, 2,
    "a forgotten walk unlocked its replacement, and a third walk went out");
  assert.equal(walk.owner.threadPagesLoading(), true,
    "the replacement walk stopped reporting itself loading");
});

test("`#3214 vt-drafts-trash`: the trashcan deletes that draft from its store and ledger, menu staying open", async () => {
  const { createDraftsList } = CHANNEL_VIEW;
  const { createChannelDrafts, createDraftLedger } = await moduleForTests("src/core/outbox/index.ts");
  const kept = new Map();
  const storage = { getItem: (k) => kept.get(k) ?? null, setItem: (k, v) => kept.set(k, v), removeItem: (k) => kept.delete(k) };
  const store = createChannelDrafts({ storage, makeRoom: () => {} });
  const ledger = createDraftLedger({ storage, now: () => 1000 });
  let drafts = [
    { kind: "quick", key: "c1\nm1\nquoted", channel: "c1", at: 900 },
    { kind: "composer", key: '["c1",null]', channel: "c1", at: 800 },
  ];
  for (const d of drafts) { store.set(d.key, `${d.kind} words`); ledger.touch(d.kind, d.key, d.channel); }
  store.save(); ledger.save();

  const make = (tag) => {
    const listeners = {};
    return { tagName: tag.toUpperCase(), children: [], style: {}, hidden: false, className: "", textContent: "",
      setAttribute() {}, getAttribute: () => null, contains: () => false,
      append(...kids) { this.children.push(...kids); },
      replaceChildren(...kids) { this.children = kids; },
      addEventListener(type, fn) { (listeners[type] ||= []).push(fn); },
      removeEventListener() {},
      fire(type, event = {}) { for (const fn of listeners[type] || []) fn({ preventDefault() {}, stopPropagation() {}, ...event }); },
      focus() { document.activeElement = this; } };
  };
  const els = { "drafts-list": make("div"), "drafts-list-rows": make("ul"),
    "drafts-list-close": make("button"), "draft-chip": make("button") };
  const prior = globalThis.document;
  globalThis.document = { createElement: make, activeElement: null, addEventListener() {}, removeEventListener() {} };
  try {
    const list = createDraftsList({
      byId: (id) => els[id], offered: () => drafts,
      openDraft: async () => { throw new Error("trash selected the draft"); },
      deleteDraft: (draft) => {
        store.delete(draft.key); store.save(); ledger.drop(draft.kind, draft.key); ledger.save();
        drafts = drafts.filter((d) => d.key !== draft.key);
      },
      channelLabel: () => "lead team", words: (d) => store.get(d.key) || "", heldStart: () => "",
      narrow: () => true, visibleViewport: () => ({ top: 0, height: 800, width: 400 }),
      changed: () => {}, guard: (run) => run(),
    });
    list.open();
    assert.equal(els["drafts-list-rows"].children.length, 2);
    const trash = els["drafts-list-rows"].children[0].children[1];
    assert.equal(trash.className, "drafts-list-trash");
    trash.fire("click");
    assert.equal(list.isOpen(), true, "the menu closed");
    assert.equal(els["drafts-list-rows"].children.length, 1, "the row stayed");
    assert.equal(store.get("c1\nm1\nquoted"), undefined);
    assert.equal(ledger.has("quick", "c1\nm1\nquoted"), false);
    assert.equal(store.get('["c1",null]'), "composer words", "the other draft went too");
    // Reload: a fresh store over the same device storage has only the other.
    const again = createChannelDrafts({ storage, makeRoom: () => {} }); again.load();
    assert.deepStrictEqual(again.keys(), ['["c1",null]']);
    // Delete on the focused row, then the empty state.
    els["drafts-list-rows"].children[0].children[0].fire("keydown", { key: "Delete" });
    assert.equal(els["drafts-list-rows"].children[0].textContent, "No drafts");
    assert.equal(list.isOpen(), true);
  } finally { globalThis.document = prior; }
});

test("`#1838`/`#3505`: two columns carry a thread's read to the right, and a reader who moves on during the landing keeps the page", async () => {
  const { createTwoColumns } = CHANNEL_VIEW;
  const carry = { id: "206", parts: ["206"], part: 0, block: 2, chunk: 1, paused: false, heardMs: 740, sentence: 3 };
  const make = () => {
    const state = {
      columns: false, screen: "main", view: "discord", channel: "C1",
      selection: { view: "thread", threadId: "t1", thread: { id: "t1" }, origin: null },
      mode: true, busy: false, snapshot: carry, log: [], land: null, owner: null,
      credential: 0, select: null,
    };
    const shown = {
      columns: () => state.columns, threadList: () => false, layout: () => "one",
      noteFit: () => false, takeListCards: () => null, takeLeftColumn: () => null,
      sideUp: () => state.columns, setColumns: (on) => { state.columns = on; },
      setThreadList() {}, askOneColumn() {}, takeOneColumn: () => null,
      whileRestoring() {}, holdListCards() {}, holdLeftColumn() {}, holdListPlace() {},
    };
    const choice = {
      chosen: () => "two", beforeColumns: () => "one", choose() {},
      noteListBefore() {}, listBefore: () => null, restoreBeforeColumns() {},
    };
    state.owner = createTwoColumns({
      el: () => ({}), leftEl: () => ({}),
      layoutChoice: choice, layoutShown: shown,
      mainColumn: () => ({ name: "main" }), sideColumn: () => ({ name: "side", mode: "thread" }),
      activeColumn: () => ({ name: "main" }), columnSide: () => false,
      useColumn: () => {}, inColumn: (_c, act) => act(),
      screen: () => state.screen, view: () => state.view, transcriptsOpen: () => false,
      columnsFitNow: () => true, threading: () => true,
      selectedChannelId: () => state.channel, selection: () => state.selection,
      channelCanon: () => ({ channel: "C1", scope: null, threads: [] }),
      settleFocus: () => {}, setStatus: () => {}, noteDeepLinkReaderMove: () => {},
      guardQuietly: (fn) => () => Promise.resolve(fn()).catch(() => {}),
      renderThreadSelect: () => {}, scheduleColumnLinks: () => {}, scheduleBackSync: () => {},
      cardAnchor: () => null, renderSideCards: () => {},
      readerPlace: () => ({ pinned: true, seen: [] }), keepReaderPlace: () => true,
      // A view switch with nothing to carry, as both of them are here.
      changeChannelView: (view) => { state.log.push(`view:${view}`); state.mode = false; state.selection.view = view; },
      viewOnScreen: () => null, rememberView: () => {}, settleUiState: () => {}, saveUiState: () => {},
      configApplied: () => true, hydrateChannelScope: () => {}, restoreChannelComposer: () => {},
      selectSideThread: (id, summary) => {
        if (state.select) return state.select(id, summary);
        state.owner.sideThreads.set("C1", { id, summary });
        state.mode = false;
        return new Promise((resolve) => { state.land = resolve; });
      },
      readerSnapshot: () => state.snapshot,
      captureCredential: () => { const standing = state.credential; return () => state.credential === standing; },
      resumeReader: (snapshot) => { state.log.push(["resume", snapshot]); return true; },
      stopReading: () => { state.log.push("stop"); state.snapshot = null; },
      shelveReaderCarry: (snapshot) => state.log.push(["shelve", snapshot]),
      setReadingMode: (on) => { state.mode = on; },
      readingMode: () => state.mode, readerBusy: () => state.busy,
      showSideList: () => {}, renderSearchInAll: () => {}, refreshSearchCount: () => {},
      closeReply: () => {}, replyState: () => ({ docked: false, target: null, pending: null, focusTaken: false }),
      nodeWithin: () => false, focusLost: () => false,
      endSearchWalk: () => {}, endRepliesWalk: () => {},
      dropReplyArrowTap: () => {}, putRepliesBack: () => {},
      rememberChannelDraft: () => {}, rememberChannelContext: () => {},
      reopenPendingReply: () => true, holdingPendingReply: (act) => act(),
      renderMainToggle: () => {}, renderOrderToggle: () => {},
      placeMainCard: () => {}, renderUnpackToggle: () => {}, renderRepliesSearch: () => {},
      noteLinkedSelection: () => {}, closeOverscroll: () => {}, renderSideFreshness: () => {},
      setTextIfChanged: () => {}, nameSideRegion: () => {},
      paintThreadCard: () => {}, replyTally: () => null,
      knownThreadChoice: () => null, openThreadChoice: () => null,
      threadName: () => "thread", threadStillKnown: () => false,
      defaultChannelView: () => "main",
      openingChannelView: () => ({ view: "main", thread: null, summary: null, origin: null }),
      followIfPinned: () => {}, scrollToNewest: () => {},
      pinsView: () => ({ only: false }), leaveThreadList: () => {},
      catchUpHeldView: () => false, readFilterKeeps: () => () => true,
      settleAfterRead: () => {}, timelineRows: () => ({ messages: [] }),
      hiddenEmpty: () => false, hidingRead: () => false,
      channelReadPosition: () => ({}), syncUnreadReplies: () => {},
      placeCardAnchor: () => true, cardsPlacedUnderLists: () => {},
      sameCardPlace: () => false, liveFollowersMain: () => false,
      transcriptPlacePostCard: () => {}, transcriptCardShown: () => false,
      reopenedViewsIncludes: () => false, channelOnScreen: () => true,
    });
    return state;
  };
  const settle = async (state) => { state.land(); await Promise.resolve(); await Promise.resolve(); };

  // The thread lands where it was going: the exact capture comes back,
  // and reading mode stood through the landing rather than after it.
  let state = make();
  state.owner.enterColumns("one", null);
  assert.equal(state.mode, true, "reading mode went off for the landing");
  assert.deepStrictEqual(state.log, ["stop", "view:main"]);
  await settle(state);
  assert.deepStrictEqual(state.log.at(-1), ["resume", carry]);

  // Voice, Documents, another screen, leaving the mode, another channel
  // or thread, and leaving columns each shelve it held instead — two
  // columns stay up behind the first three, so the layout alone can't say.
  for (const move of [
    (s) => { s.view = "voice"; }, (s) => { s.view = "docs"; },
    (s) => { s.screen = "settings"; }, (s) => { s.mode = false; },
    (s) => { s.channel = "C2"; }, (s) => { s.columns = false; },
    (s) => { s.owner.sideThreads.set("C1", { id: "t2", summary: null }); },
  ]) {
    state = make();
    state.owner.enterColumns("one", null);
    move(state);
    await settle(state);
    assert.deepStrictEqual(state.log.at(-1), ["shelve", carry],
      `the capture wasn't shelved held: ${JSON.stringify(state.log)}`);
  }

  // A read of the reader's own standing — a document's, which has no
  // snapshot — drops the capture rather than killing that read or
  // shelving over its one kept place.
  state = make();
  state.owner.enterColumns("one", null);
  state.busy = true;
  await settle(state);
  assert.deepStrictEqual(state.log, ["stop", "view:main"]);

  // A forget during the landing drops the carry whole (`#3469`). Left to the
  // screen check alone, the forget's own clearing — reading mode off, the
  // side threads gone — took the shelve branch above, and the place was
  // stamped with the replacement's identity at save time. The second shape
  // leaves the screen exactly where a resume wants it, so neither branch can
  // pass on the other's clearing.
  for (const forget of [
    (s) => { s.credential += 1; s.mode = false; s.owner.sideThreads.clear(); },
    (s) => { s.credential += 1; },
  ]) {
    state = make();
    state.owner.enterColumns("one", null);
    forget(state);
    await settle(state);
    assert.deepStrictEqual(state.log, ["stop", "view:main"],
      `a dead capture resumed or shelved the old read: ${JSON.stringify(state.log)}`);
  }

  // The throw on the way to the read answers the same way. Standing, the
  // capture is the read's only copy and it shelves; behind a forget nested
  // in the select, the same throw shelves nothing and still travels.
  state = make();
  state.select = () => { throw new Error("the select threw"); };
  assert.throws(() => state.owner.enterColumns("one", null), /the select threw/);
  assert.deepStrictEqual(state.log.at(-1), ["shelve", carry],
    "fixture: a standing throw didn't shelve, so the dead one proves nothing");
  state = make();
  state.select = () => { state.credential += 1; throw new Error("the select threw"); };
  assert.throws(() => state.owner.enterColumns("one", null), /the select threw/);
  assert.deepStrictEqual(state.log, ["stop", "view:main"],
    `a throw behind the forget shelved the old read: ${JSON.stringify(state.log)}`);

  // A read in Main keeps the view switch's own rules: no capture at all.
  state = make();
  state.selection = { view: "main", threadId: null, thread: null, origin: null };
  state.owner.sideThreads.set("C1", { id: "t1", summary: null });
  state.owner.enterColumns("one", null);
  await settle(state);
  assert.deepStrictEqual(state.log, []);
});

// ---- `#3469` review: the credential forget, surface by surface ----------------------------------
//
// One fake element for the glossary and label surfaces below: what they touch and no more, with
// `textContent` reading through children so a blanking can be judged whole.

class ForgetNode {
  constructor(tagName = "div") {
    this.tagName = String(tagName).toUpperCase();
    this.nodeType = 1;
    this.className = "";
    this.children = [];
    this.parentNode = null;
    this.hidden = false;
    this.disabled = false;
    this.value = "";
    this.title = "";
    this.scrollTop = 0;
    this.isConnected = true;
    this.attributes = new Map();
    this.listeners = new Map();
    this.style = { setProperty() {}, removeProperty() {} };
    this._text = "";
  }
  get textContent() { return this._text + this.children.map((kid) => kid.textContent ?? "").join(""); }
  set textContent(value) { this._text = String(value ?? ""); this.children = []; }
  get classList() {
    const node = this;
    return { contains: (name) => node.className.split(/\s+/).includes(name) };
  }
  setAttribute(name, value) { this.attributes.set(name, String(value)); }
  getAttribute(name) { return this.attributes.has(name) ? this.attributes.get(name) : null; }
  hasAttribute(name) { return this.attributes.has(name); }
  removeAttribute(name) { this.attributes.delete(name); }
  append(...kids) { for (const kid of kids) { kid.parentNode = this; this.children.push(kid); } }
  replaceChildren(...kids) { this._text = ""; this.children = []; this.append(...kids); }
  replaceWith(next) {
    const parent = this.parentNode;
    if (!parent) return;
    next.parentNode = parent;
    parent.children[parent.children.indexOf(this)] = next;
    this.parentNode = null;
  }
  addEventListener(type, fn) { this.listeners.set(type, [...(this.listeners.get(type) || []), fn]); }
  removeEventListener(type, fn) { this.listeners.set(type, (this.listeners.get(type) || []).filter((one) => one !== fn)); }
  fire(type, event = {}) {
    for (const fn of [...(this.listeners.get(type) || [])]) {
      fn({ target: this, currentTarget: this, preventDefault() {}, stopPropagation() {}, ...event });
    }
  }
  focus() {}
  getBoundingClientRect() { return { top: 100, left: 100, bottom: 140, right: 300, width: 200, height: 40 }; }
  contains(node) { return node === this || this.children.some((kid) => kid.contains?.(node)); }
  closest() { return null; }
  all() { return this.children.flatMap((kid) => [kid, ...(kid.all?.() || [])]); }
  querySelectorAll(selector) {
    const wanted = selector.startsWith(".") ? selector.slice(1) : null;
    return this.all().filter((one) => wanted ? one.classList?.contains(wanted)
      : one.tagName === selector.toUpperCase());
  }
  querySelector(selector) { return this.querySelectorAll(selector)[0] ?? null; }
}

/** A page of forgotten surfaces: elements made on first ask, and the globals they read. */
function forgetPage() {
  const els = new Map();
  const byId = (id) => {
    if (!els.has(id)) { const node = new ForgetNode("div"); node.id = id; els.set(id, node); }
    return els.get(id);
  };
  const documentNode = new ForgetNode("document");
  documentNode.createElement = (tag) => new ForgetNode(tag);
  documentNode.createTextNode = (text) => ({ nodeType: 3, textContent: String(text), parentNode: null });
  documentNode.getElementById = (id) => els.get(id) ?? null;
  documentNode.documentElement = Object.assign(new ForgetNode("html"), { clientWidth: 1200, clientHeight: 800 });
  documentNode.body = new ForgetNode("body");
  documentNode.activeElement = null;
  return { els, byId, document: documentNode };
}

async function forgetSettle() {
  for (let at = 0; at < 5; at += 1) await new Promise((resolve) => setImmediate(resolve));
}

test("`#3469` review: the summary watch stops and a card re-read already under way draws nothing behind itself", async () => {
  const { createSummaryWatch, createCardRefresh } = CHANNEL_VIEW;
  const timers = [];
  let fired = 0;
  const watch = createSummaryWatch({
    setTimer: (run, ms) => { const timer = { run, ms, cleared: false }; timers.push(timer); return timer; },
    clearTimer: (timer) => { timer.cleared = true; },
    fired: () => { fired += 1; },
  });
  watch.owe("cards", 5000, 1000);
  watch.forget();
  assert.deepStrictEqual([timers[0].cleared, watch.at()], [true, Infinity]);
  timers[0].run();
  assert.equal(fired, 0, "a firing already queued re-read the channel");
  // Cards drawn since say what they're owed again.
  watch.owe("cards", 9000, 1000);
  timers[1].run();
  assert.equal(fired, 1);

  // The re-read itself is the thread list's; the renders behind it are this owner's.
  const log = [];
  let land;
  const refresh = createCardRefresh({
    notePageBuild: () => false,
    pageBuildChanged: () => {},
    view: () => "discord",
    selectedChannelId: () => "c1",
    forgetThreadRead: () => {},
    refreshThreadDirectory: () => new Promise((resolve) => { land = resolve; }),
    renderThreadHeading: () => log.push("heading"),
    renderSideColumn: () => log.push("side"),
    selectionView: () => "thread",
    renderReplyLinks: () => log.push("links"),
    isTextField: () => false,
    collapsedCurrent: () => 3,
    collapsedChanged: (n) => n,
    setStatus: () => {},
  });
  const under = refresh.summaryWatchFired();
  refresh.forget();
  land();
  await under;
  assert.deepStrictEqual(log, [], "a forgotten re-read drew the heading, side column or links back");
});

test("`#3469` review: the glossary goes whole, the agent check stands down before its next ask, and the reader's hidden terms stand", async () => {
  const { createGlossaryView } = CHANNEL_VIEW;
  const page = forgetPage();
  const calls = [];
  const timers = [];
  let lookups = 0;
  const api = async (path) => {
    calls.push(path);
    if (path.startsWith("/api/v1/glossary/terms")) {
      return { terms: [{ term: "zephyr", definition: "the runner cache", source: null, origin: "dynamic" }] };
    }
    if (path.endsWith("/glossary/candidate")) return { term: "zephyr" };
    if (path.endsWith("/glossary/lookup")) {
      lookups += 1;
      return lookups === 1
        ? { state: "found", term: "zephyr", definition: "the runner cache", saved: true,
            source: { kind: "message", href: "?m=discord:C1:204", label: "ada in #lead" } }
        : { state: "missing", reason: "nothing said it" };
    }
    if (path.endsWith("/reply")) return { posted: { id: "q1" } };
    return { state: "waiting" };
  };
  const row = new ForgetNode("li");
  row.textContent = "the zephyr is warm again";
  const range = {
    toString: () => "zephyr",
    startContainer: row,
    getBoundingClientRect: () => ({ top: 100, left: 100, bottom: 120 }),
    cloneRange() { return range; },
  };
  const was = { document: globalThis.document, window: globalThis.window,
    getSelection: globalThis.getSelection, setTimeout: globalThis.setTimeout };
  globalThis.document = page.document;
  globalThis.window = { document: page.document, innerHeight: 800, scrollY: 0, scrollX: 0 };
  globalThis.getSelection = () => ({ isCollapsed: false, rangeCount: 1, getRangeAt: () => range });
  globalThis.setTimeout = (run, ms) => { timers.push({ run, ms }); return timers.length; };
  try {
    page.byId("discord-log");
    page.byId("glossary-panel").hidden = true;
    page.byId("glossary-popover").hidden = true;
    const view = createGlossaryView({
      byId: page.byId,
      api,
      selectedChannelId: () => "C1",
      glossaryAvailable: () => true,
      idsOf: () => ["m1"],
      openDocument: () => {},
      tokenKnown: () => true,
      jumpToMessage: () => {},
      storage: () => ({ getItem: () => JSON.stringify(["moonbase"]), setItem() {} }),
    });
    // The first selection loads the terms, lazily, and only once for the channel.
    page.document.fire("selectionchange");
    await forgetSettle();
    page.document.fire("selectionchange");
    await forgetSettle();
    assert.equal(calls.filter((path) => path.startsWith("/api/v1/glossary/terms")).length, 1);
    // A linked term in the list, as a linking pass would have left it.
    const linked = new ForgetNode("button");
    linked.className = "glossary-term";
    linked.setAttribute("data-glossary-term", "zephyr");
    linked.textContent = "zephyr";
    page.byId("discord-log").append(linked);
    // The popover with a definition and its source, then the full-screen glossary
    // opened and closed again: `close()` keeps its list for a reopen.
    page.byId("selection-chip-wtf").fire("click");
    await forgetSettle();
    page.byId("glossary-popover-define").fire("click");
    await forgetSettle();
    assert.match(page.byId("glossary-popover-body").textContent, /runner cache/);
    assert.equal(page.byId("glossary-popover-link").getAttribute("href"), "?m=discord:C1:204");
    page.byId("glossary-popover-open").fire("click");
    await forgetSettle();
    assert.match(page.byId("glossary-panel-list").textContent, /zephyr/);
    assert.equal(view.closePanel(), true);
    assert.match(page.byId("glossary-panel-list").textContent, /zephyr/, "a close emptied what it keeps");
    // A second lookup finds nothing, the reader asks the agent, and the check
    // is waiting out its fifteen seconds when the credential goes.
    page.byId("selection-chip-wtf").fire("click");
    await forgetSettle();
    page.byId("glossary-popover-define").fire("click");
    await forgetSettle();
    page.byId("glossary-popover-ask").fire("click");
    await forgetSettle();
    assert.equal(calls.filter((path) => path.endsWith("/glossary/extract")).length, 1);
    assert.equal(timers.length, 1);
    assert.equal(timers[0].ms, 15000);

    view.forget();
    assert.deepStrictEqual(
      [page.byId("glossary-popover").hidden, page.byId("glossary-popover-term").textContent,
        page.byId("glossary-popover-body").textContent, page.byId("glossary-popover-state").textContent,
        page.byId("glossary-candidate").value, page.byId("glossary-popover-link").textContent,
        page.byId("glossary-popover-link").getAttribute("href")],
      [true, "", "", "", "", "", null], "the hidden popover kept the term, its words or its source");
    assert.deepStrictEqual(
      [page.byId("glossary-panel").hidden, page.byId("glossary-panel-list").children.length,
        page.byId("glossary-panel-count").textContent, page.byId("glossary-panel-search").value],
      [true, 0, "", ""], "the hidden glossary kept its terms");
    assert.equal(page.byId("discord-log").querySelectorAll(".glossary-term").length, 0,
      "a glossary link still names its term in the list");
    assert.match(page.byId("glossary-hidden-list").textContent, /moonbase/,
      "the terms the reader hid went with the credential");
    // The check's timer fires and asks nothing, however often it would have.
    const askedAtForget = calls.length;
    timers[0].run();
    await forgetSettle();
    assert.equal(calls.length, askedAtForget, "the agent check re-asked under the next credential");
    // `termsAskedFor` went too, so the same channel loads again.
    page.document.fire("selectionchange");
    await forgetSettle();
    assert.ok(calls.slice(askedAtForget).some((path) => path.startsWith("/api/v1/glossary/terms")),
      "the same channel never loaded its terms again");
  } finally {
    Object.assign(globalThis, was);
  }
});

test("`#3469` review: the label picker forgets its messages whole and a write run stops where it stands; the filter's drawn rows go", async () => {
  const { createLabelPicker, createLabelsFilter } = CHANNEL_VIEW;
  const page = forgetPage();
  const entries = [{ name: "kvm", count: 3 }, { name: "merge queue", count: 2, plain: true }];
  const writes = [];
  const applied = [];
  let refreshes = 0;
  let landWrite;
  const was = { document: globalThis.document, window: globalThis.window };
  globalThis.document = page.document;
  globalThis.window = { document: page.document };
  try {
    const picker = createLabelPicker({
      byId: page.byId,
      entries: () => entries,
      refreshLabels: async () => { refreshes += 1; },
      channel: () => "C1",
      held: (id, fallback) => fallback,
      isPinned: () => false,
      togglePin: async () => {},
      write: (channel, id, name, present) => {
        writes.push([channel, id, name, present]);
        return new Promise((resolve) => { landWrite = resolve; });
      },
      apply: (answer) => applied.push(answer),
      online: () => true,
      narrow: () => false,
      visibleViewport: () => ({ top: 0, left: 0, panTop: 0, panLeft: 0, height: 800, width: 1200 }),
      guard: (run) => { void run(); },
    });
    const messages = ["m1", "m2"].map((id) => ({
      id, channel_id: "C1", content: `whole words of ${id}`,
      labels: ["kvm"], plain_labels: [], manual_labels: ["#kvm"],
    }));
    picker.open(messages, new ForgetNode("li"), new ForgetNode("button"));
    await forgetSettle();
    assert.match(page.byId("label-picker-list").textContent, /merge queue/);
    assert.equal(refreshes, 1);
    // Closed first, as the toggle leaves it: `close()` is where the messages
    // used to survive, so reopening isn't what this forget is judged on.
    picker.close();
    picker.open(messages, new ForgetNode("li"), new ForgetNode("button"));
    await forgetSettle();
    // Removing #kvm writes both messages, one at a time; the first is held.
    const remove = page.byId("label-picker-current").all()
      .find((node) => node.className === "label-picker-remove");
    remove.fire("click");
    await forgetSettle();
    assert.deepStrictEqual(writes, [["C1", "m1", "#kvm", false]]);
    const refreshesAtForget = refreshes;
    picker.forget();
    assert.deepStrictEqual(
      [picker.isOpen(), page.byId("label-picker").hidden, page.byId("label-picker-list").children.length,
        page.byId("label-picker-current").children.length, page.byId("label-picker-note").textContent,
        page.byId("label-picker-input").value],
      [false, true, 0, 0, "", ""], "the hidden picker kept the row's labels");
    landWrite({ event: { channel_id: "C1", message_id: "m1", revision: 9 }, name: "#kvm", changed: true });
    await forgetSettle();
    assert.deepStrictEqual(writes, [["C1", "m1", "#kvm", false]],
      "the run wrote the rest of its messages under the next credential");
    assert.deepStrictEqual([applied, refreshes], [[], refreshesAtForget],
      "a forgotten write folded its answer in, or re-read the labels behind itself");
    // Not left busy: the next credential's picker opens and draws.
    picker.open(messages, new ForgetNode("li"), new ForgetNode("button"));
    await forgetSettle();
    assert.equal(picker.isOpen(), true);

    // The filter: drawn names and counts, the pin count included, and a labels
    // read the opening started that lands after the forget.
    let query = "label:#kvm";
    let landLabels;
    const word = new ForgetNode("span");
    word.className = "labels-filter-word";
    page.byId("labels-button").append(word);
    const filter = createLabelsFilter({
      byId: page.byId,
      entries: () => entries.map((entry) => ({ ...entry, grouped: false, spellings: [entry.name] })),
      refreshLabels: () => new Promise((resolve) => { landLabels = resolve; }),
      pinCount: () => 7,
      pinLoaded: () => true,
      pinnedOnly: () => false,
      setPinnedOnly: () => {},
      query: () => query,
      filterToLabel: () => {},
      clearLabelQuery: () => { query = ""; },
      guard: (run) => { void run(); },
    });
    page.byId("labels-filter-input").value = "kv";
    filter.setOpen(true);
    assert.match(page.byId("labels-listbox").textContent, /7 in this channel/);
    // The page clears its own search first, which is what leaves the button
    // saying only "Labels" once the filter restates it.
    query = "";
    filter.forget();
    landLabels();
    await forgetSettle();
    assert.deepStrictEqual(
      [filter.open(), page.byId("labels-panel").hidden, page.byId("labels-listbox").children.length,
        page.byId("labels-panel-state").textContent, word.textContent,
        page.byId("labels-button").getAttribute("data-active-label")],
      [false, true, 0, "", "Labels", null],
      "the hidden listbox kept its rows, or a late read drew them back");
    assert.equal(page.byId("labels-filter-input").value, "kv", "the reader's filter words went");
  } finally {
    Object.assign(globalThis, was);
  }
});

test("`#3469` review: the folds blank every summary they drew and both notes, and a redraw already scheduled draws nothing back", async () => {
  const { createFolding } = CHANNEL_VIEW;
  const page = forgetPage();
  const frames = [];
  let column = "main";
  const tools = { held: 1, owed: false };
  const was = { document: globalThis.document, requestAnimationFrame: globalThis.requestAnimationFrame };
  globalThis.document = page.document;
  globalThis.requestAnimationFrame = (run) => { frames.push(run); return frames.length; };
  try {
    const folding = createFolding({
      clock: { setTimeout: () => 1, clearTimeout() {} },
      byId: (id) => page.byId(column === "side" && id === "summary-note" ? "side-summary-note" : id),
      leftById: page.byId,
      inThisColumn: (fn) => fn,
      inOtherColumn: () => {},
      eachColumn: (fn) => { for (const one of ["main", "side"]) { column = one; fn(); } column = "main"; },
      preservingScroll: (fn) => fn(),
      collapsedLines: { current: () => 3 },
      api: async (path) => ({ summary: `words for ${path.split("/").at(-2)}`, backend: "a model" }),
      withThreadQuery: (path) => path,
      selectedChannelId: () => "C1",
      threadForMessageId: () => null,
      setStatus: () => {},
      view: () => "discord",
      searchLinks: () => false,
      threadOf: () => null,
      rowMessages: () => [],
      currentScope: () => "",
      threadHue: () => 0,
      activeTools: () => tools,
    });
    // One folded row in a list the reader isn't looking at, as a hidden column leaves it.
    const li = new ForgetNode("li");
    li.setAttribute("data-collapsed", "true");
    const entry = {
      li, body: new ForgetNode("div"), fold: new ForgetNode("button"), foldText: "long",
      id: "m1", also: [], note: new ForgetNode("div"), mark: new ForgetNode("span"),
      said: new ForgetNode("span"), elided: new ForgetNode("div"),
    };
    entry.note.append(entry.mark, entry.said);
    li.foldEntry = entry;
    li.append(entry.body, entry.note);
    page.byId("side-log").append(li);
    folding.summaryRows.setMode(true);
    folding.expandedIds.add("m9");
    folding.summaryRows.ask([{ id: "m1" }]);
    await forgetSettle();
    frames.shift()();
    assert.match(entry.said.textContent, /words for m1/);
    assert.equal(entry.body.hidden, true, "the summary didn't cover the opening lines");
    assert.match(page.byId("summary-note").textContent, /a model/);
    page.byId("side-summary-note").textContent = page.byId("summary-note").textContent;
    folding.summaryRows.setDisabledByServer("no key here");
    page.byId("summarise").disabled = true;
    page.byId("summarise").title = "Summaries are unavailable on this server: no key here";
    // Another answer lands and schedules its redraw; the credential goes first.
    folding.summaryRows.ask([{ id: "m2" }]);
    await forgetSettle();
    assert.equal(frames.length, 1);
    folding.forgetSummaries();
    frames.shift()();
    assert.deepStrictEqual(
      [entry.said.textContent, entry.note.hidden, entry.body.hidden, li.getAttribute("data-summarised"),
        li.getAttribute("title"), page.byId("summary-note").textContent, page.byId("summary-note").hidden,
        page.byId("side-summary-note").textContent, page.byId("summarise").disabled,
        page.byId("summarise").title, folding.summaryRows.held("m1")],
      ["", true, false, "false", "", "", true, "", false, "", undefined],
      "a summary, a note or the disabled reason survived, or the scheduled redraw put one back");
    assert.deepStrictEqual(
      [folding.summaryRows.mode(), li.getAttribute("data-collapsed"), folding.expandedIds.has("m9")],
      [true, "true", true], "the reader's mode, fold or opened messages went with the credential");
  } finally {
    Object.assign(globalThis, was);
  }
});

test("`#3469` fold: a multi-message pin loop stops at the credential it captured", async () => {
  const { createPinSync } = CHANNEL_VIEW;
  const { createPins } = await moduleForTests("src/core/annotations/index.ts");
  const pins = createPins();
  let generation = 0;
  const writes = [];
  const said = [];
  let drawn = 0;
  let hold = null;
  const sync = createPinSync({
    captureCredential: () => { const at = generation; return () => generation === at; },
    pins,
    channel: () => "C1",
    forget: (channel) => pins.forget(channel),
    read: async () => ({ channel_id: "C1", revision: 3, limit: 50, pins: [] }),
    write: async (channel, id, request, stands) => {
      // The page's queue in miniature.
      if (!stands()) throw Object.assign(new Error("stale"), { credentialStale: true });
      writes.push(id);
      if (hold) await hold;
      return { revision: 9, pin: { message_id: id, ...request(), content_html: "", truncated: false, pinned_at_ms: 1 }, unpinned: [] };
    },
    drawn: () => { drawn += 1; },
    guard: (run) => run(),
    online: () => true,
    status: (text) => said.push(text),
    service: () => "Slack",
    now: () => 1000,
  });
  const message = (id) => ({ id, author: "Ada", author_id: "U1", content: id, timestamp: "2026-11-02T00:00:00Z" });
  pins.forget("C1");

  // The first write is on the wire when the credential goes, and the
  // replacement's read rebinds the same channel meanwhile. The channel check
  // alone would have taken the answer and gone on to the next message.
  let release;
  hold = new Promise((resolve) => { release = resolve; });
  const toggling = sync.toggle([message("M1"), message("M2"), message("M3")]);
  await new Promise((resolve) => setImmediate(resolve));
  assert.deepStrictEqual(writes, ["M1"], "fixture: the loop wasn't waiting on its first write");
  generation += 1;
  pins.forget("C1");
  const drawnBefore = drawn;
  release();
  await toggling;
  assert.deepStrictEqual(writes, ["M1"],
    "the pin loop enqueued the next message under the replacement");
  assert.equal(pins.isPinned("C1", "M1"), false,
    "a stale pin answer landed in the replacement's list");
  assert.equal(drawn, drawnBefore, "a stale pin redrew the rows");
  assert.deepStrictEqual(said, [], "a stale pin said something");

  // The replacement's own tap still pins.
  await sync.toggle([message("M4")]);
  assert.deepStrictEqual(writes, ["M1", "M4"], "a live tap didn't pin");
});

test("`#3469` fold: forgetting the floating reply takes a Documents reply, the held selection with it", async () => {
  await withReplyWindow(async () => {
    const page = await replyRoutePage();
    const sent = [];
    // A Documents reply is the one the Documents forget can't reach: its
    // send is a closure over the document it quoted.
    page.quoting.openDocumentReply("the words only that token read", null, "Notes",
      async (text) => { sent.push(text); }, "C1");
    page.element("quick-reply-text").value = "my unsent words";
    page.element("quick-reply-to-main").checked = true;
    const row = page.element("held-row");
    row.messages = [{ id: "m1" }];
    row.replyButton = page.element("held-button");
    const timer = setTimeout(() => {}, 60000);
    timer.unref?.();
    page.quoting.holdQuote({ row, button: row.replyButton, text: "held words", timer });
    assert.equal(page.quoting.quickReplyOpen(), true, "fixture: no box stands");

    // The clearing itself (`#3469` surfaces review). This used to assert a
    // 60-second timer hadn't fired by the next line, which a forget that
    // left it armed would have passed just as well.
    const realClear = globalThis.clearTimeout;
    const cleared = [];
    globalThis.clearTimeout = (one) => { cleared.push(one); return realClear(one); };
    try {
      page.quoting.forget();
    } finally {
      globalThis.clearTimeout = realClear;
    }

    assert.equal(page.quoting.quickReplyOpen(), false);
    assert.equal(page.quoting.held(), null, "the held selection stood");
    assert.ok(cleared.includes(timer), "the held selection's timer wasn't cleared");
    assert.deepStrictEqual([page.element("quick-reply").hidden,
      page.element("quick-reply-quote").textContent,
      page.element("quick-reply-state").textContent,
      page.element("quick-reply-text").value,
      page.element("quick-reply-to-main").checked],
      [true, "", "", "", false], "the hidden DOM still held the document");
    // Words back in the box first, as on the page: an empty box answers
    // "nothing to send" whether the record went or not.
    page.element("quick-reply-text").value = "words typed after the forget";
    await page.quoting.sendQuickReply();
    assert.deepStrictEqual(sent, [], "Send posted through the forgotten document's closure");
    assert.deepStrictEqual(page.queued, []);

    // A box closed before the credential went holds just as much, so the
    // forget empties the DOM whether anything stood open or not.
    page.quoting.openDocumentReply("closed words", null, "Notes", async () => {}, "C1");
    page.element("quick-reply-text").value = "closed draft";
    page.quoting.closeQuickReply();
    assert.equal(page.element("quick-reply-quote").textContent, "closed words",
      "fixture: closing already emptied it, so the forget has nothing to prove");
    page.quoting.forget();
    assert.deepStrictEqual([page.element("quick-reply-quote").textContent,
      page.element("quick-reply-state").textContent, page.element("quick-reply-text").value],
      ["", "", ""]);
  });
});

test("`#3469` surfaces review: the forget takes whichever reply record stands, and a document reply on the wire touches no later box", async () => {
  await withReplyWindow(async () => {
    // A quoted reply opened over a Documents one, through the owner's own
    // openers. The owner keeps the two exclusive itself now (the test
    // below), and closing still takes both records down rather than
    // trusting that, so no record survives this either way.
    const page = await replyRoutePage();
    const sent = [];
    page.quoting.openDocumentReply("the document's words", null, "Notes",
      async (text) => { sent.push(text); }, "C1");
    const message = { id: "m1", author: "ada" };
    page.canon().messages = [message];
    const row = { messages: [message], parentNode: null,
      getBoundingClientRect: () => ({ top: 0, bottom: 40, left: 0, right: 300, width: 300, height: 40 }) };
    page.quoting.openSentenceReply(row, "m1", "the message's words", null);
    assert.equal(page.quoting.quickReplyOpen(), true, "fixture: no box stands");
    assert.equal(page.element("quick-reply-quote").textContent, "the message's words",
      "fixture: the quoted reply didn't open over the document's");

    page.quoting.forget();

    assert.equal(page.quoting.quickReplyOpen(), false,
      "one record stood behind the box the forget emptied");
    assert.equal(page.quoting.quickReplyOpenKey(), null);
    page.element("quick-reply-text").value = "words typed after the forget";
    await page.quoting.sendQuickReply();
    assert.deepStrictEqual(sent, [], "Send posted through the document's closure");
    assert.deepStrictEqual(page.queued, [], "Send queued the quoted reply that stood beside it");

    // A document reply already on the wire when the credential goes, on
    // both endings. Its send is held here, which is the position a real
    // one is in when the answer returns after the client's last check:
    // the closure settles whole, and only the box's identity keeps it
    // from closing or wording the box that came next.
    for (const ending of ["answered", "refused"]) {
      const flying = await replyRoutePage();
      let settle;
      flying.quoting.openDocumentReply("the old document", null, "Notes",
        () => new Promise((resolve, reject) => { settle = { resolve, reject }; }), "C1");
      flying.element("quick-reply-text").value = "my answer to the old one";
      const sending = flying.quoting.sendQuickReply();
      assert.ok(settle, `fixture: the ${ending} send never went out`);
      flying.quoting.forget();
      flying.quoting.openDocumentReply("the replacement's document", null, "Notes",
        async () => {}, "C1");
      flying.element("quick-reply-text").value = "words under the replacement";
      if (ending === "answered") settle.resolve();
      else settle.reject(new Error("the credential changed while the request was on the wire"));
      await sending;
      assert.equal(flying.quoting.quickReplyOpen(), true,
        `${ending}: a send on the wire closed the replacement's box`);
      assert.deepStrictEqual([flying.element("quick-reply-quote").textContent,
        flying.element("quick-reply-state").textContent,
        flying.element("quick-reply-text").value],
        ["the replacement's document", "Notes", "words under the replacement"],
        `${ending}: a send on the wire worded or emptied the replacement's box`);
    }
  });
});

test("`#3469` surfaces follow-up: Quoting's openers keep one record behind the box, each draft under its own key", async () => {
  await withReplyWindow(async () => {
    // Every quoted opener — the chip, a draft, React, a floated reply —
    // comes through `openQuickReplyFor`, and the Documents React through
    // its own, so the two directions here are the whole surface. The
    // page's outside-tap handler used to be what kept them apart, which
    // left the owner able to stand both records behind the one box and
    // kept the standing words under each key when it closed.
    const page = await replyRoutePage();
    const sent = [];
    const message = { id: "m1", author: "ada" };
    page.canon().messages = [message];
    const row = { messages: [message], parentNode: null,
      getBoundingClientRect: () => ({ top: 0, bottom: 40, left: 0, right: 300, width: 300, height: 40 }) };
    const openDocument = () => page.quoting.openDocumentReply("the document's words", null, "Notes",
      async (text) => { sent.push(text); }, "C1");
    const openQuoted = () => page.quoting.openSentenceReply(row, "m1", "the message's words", null);

    openDocument();
    page.element("quick-reply-text").value = "words for the document";
    assert.equal(page.element("quick-reply-dock").hidden, true,
      "fixture: a Documents reply offers the dock");
    openQuoted();
    assert.equal(page.quoting.quickReplyOpenKey(),
      page.quoting.quickReplyKey("C1", "m1", "the message's words"));
    assert.deepStrictEqual([page.element("quick-reply-quote").textContent,
      page.element("quick-reply-text").value,
      page.element("quick-reply-dock").hidden],
      ["the message's words", "", false],
      "the quoted reply inherited the document's words, or its missing dock");
    page.element("quick-reply-text").value = "words for the message";

    // Back to the document: its own draft, not the message's, which is
    // what standing both records behind one box used to blur on close.
    openDocument();
    assert.equal(page.quoting.quickReplyOpenKey(),
      page.quoting.quickReplyKey("document", "the document's words", "the document's words"));
    assert.deepStrictEqual([page.element("quick-reply-text").value,
      page.element("quick-reply-dock").hidden], ["words for the document", true],
      "the document's draft wasn't kept under its own key");
    openQuoted();
    assert.equal(page.element("quick-reply-text").value, "words for the message",
      "the quoted draft wasn't kept under its own key");

    // Send acts on the record the reader sees, and only that one.
    await page.quoting.sendQuickReply();
    assert.deepStrictEqual(sent, [], "Send posted through the document's closure");
    assert.equal(page.queued.length, 1, "the quoted reply didn't send");
    assert.equal(page.quoting.quickReplyOpen(), false,
      "a record stood behind the box Send closed");

    // The other direction, on a fresh owner: a Documents React over a
    // quoted reply, sent through the document alone.
    const other = await replyRoutePage();
    const posted = [];
    other.canon().messages = [message];
    other.quoting.openSentenceReply(row, "m1", "the message's words", null);
    other.element("quick-reply-text").value = "words for the message";
    other.quoting.openDocumentReply("the document's words", null, "Notes",
      async (text) => { posted.push(text); }, "C1");
    assert.equal(other.element("quick-reply-text").value, "",
      "the Documents reply inherited the message's words");
    other.element("quick-reply-text").value = "words for the document";
    await other.quoting.sendQuickReply();
    assert.equal(posted.length, 1, "the Documents reply didn't send");
    assert.deepStrictEqual(other.queued, [], "Send queued the quoted reply that stood beside it");
    assert.equal(other.quoting.quickReplyOpen(), false);
    // The quoted draft is still where its key keeps it.
    other.quoting.openSentenceReply(row, "m1", "the message's words", null);
    assert.equal(other.element("quick-reply-text").value, "words for the message");
  });
});

test("`#3469`: a seek whose credential goes mid-walk reads nothing more and says nothing final", async () => {
  const { createReplyArrows, freshReplyArrows } = CHANNEL_VIEW;
  const make = (state) => {
    const active = freshReplyArrows();
    const area = { hidden: false, children: [], scrollTop: 0, clientHeight: 100, getBoundingClientRect: () => ({ top: 0, bottom: 100, height: 100 }) };
    return createReplyArrows({
      el: (id) => (id === "discord-log" ? { children: [] } : id === "scroll-area" ? area : { hidden: true, children: [] }),
      leftEl: () => ({ hidden: true, getBoundingClientRect: () => ({ top: 0, bottom: 0, height: 0 }) }),
      inThisColumn: (fn) => fn, guardQuietly: (fn) => fn, gatherFromReply: () => {},
      filterState: () => ({ hold: null }),
      endFilterWalk: () => state.calls.push("endFilter"), endSearchWalks: () => state.calls.push("endSearch"),
      selectLanded: () => {}, setSearchOpen: () => {}, openReadRun: () => {},
      renderScrollTools: () => {}, nudge: () => {},
      setStatus: (text) => state.status.push(text),
      channelContextKey: () => "ctx", heldMessage: () => null, inView: () => true,
      selection: () => ({ view: state.view, threadId: null }), threading: () => true,
      olderPages: () => ({ moreAbove: state.moreAbove, cursor: state.moreAbove ? "c1" : null, inFlight: state.inFlight }),
      viewKey: () => state.view,
      channelCanon: () => ({ views: new Map([["flat", {}]]) }),
      selectedChannelId: () => "C1",
      changeChannelView: async () => { state.calls.push("changeView"); state.view = "flat"; if (state.flipOnChange) state.stands = false; },
      channelReadsBusy: () => false,
      loadOlder: async () => { state.calls.push("loadOlder"); },
      jumpAround: async () => { state.calls.push("jumpAround"); if (state.flipOnJump) state.stands = false; return false; },
      captureCredential: () => () => state.stands,
      walkCursorOwed: () => false, hidingRead: () => false,
      timelineMessages: () => [], hiddenEmpty: () => false, readHiding: () => false,
      layoutColumns: () => false,
      columnSteps: () => ({ pause: () => {}, resume: () => {} }),
      activeArrows: () => active,
      replyJumpTicket: () => { let n = 0; return { current: () => n, bump: () => { n += 1; } }; },
    });
  };
  const fresh = (over = {}) => ({ stands: true, view: "main", moreAbove: true, inFlight: false, calls: [], status: [], ...over });

  // A capture that doesn't stand at once: the tap noticed the replacement
  // itself, so it ends no walk, arrives nowhere and says nothing.
  const atOnce = fresh({ stands: false });
  let arrived = 0;
  await make(atOnce).seekMessage("p1", () => { arrived += 1; return false; }, () => false);
  assert.deepStrictEqual([atOnce.calls, atOnce.status, arrived], [[], [], 0]);

  // Waiting on a step back when the forget replaces the older record: the
  // fresh record isn't in flight, so the wait simply exits. Nothing else
  // would notice, and the island read must not go out under the replacement.
  const waiting = fresh({ inFlight: true });
  const seek = make(waiting).seekMessage("p1", () => false, () => false);
  setTimeout(() => { waiting.stands = false; waiting.inFlight = false; }, 10);
  await seek;
  assert.deepStrictEqual(waiting.calls, ["endFilter", "endSearch"],
    "a seek waiting on a forgotten step read around its target anyway");
  assert.deepStrictEqual(waiting.status, [], "a forgotten seek said something on the status line");

  // The island read itself goes stale, which reads here as an ordinary
  // miss, with the replacement's cursor already standing. The walk doesn't
  // read older pages for the old target, and its only line is the one it
  // said before the credential went.
  const island = fresh({ flipOnJump: true });
  await make(island).seekMessage("p1", () => false, () => false);
  assert.deepStrictEqual(island.calls, ["endFilter", "endSearch", "jumpAround"],
    "a stale island miss walked older pages under the replacement");
  assert.deepStrictEqual(island.status, ["Loading the message…"]);

  // Opening All, where the forget reopens All itself: the view alone can't
  // tell whose All it is, so no second island attempt follows the change.
  const opening = fresh({ flipOnChange: true });
  await make(opening).seekMessage("p1", () => false, () => true);
  assert.deepStrictEqual(opening.calls, ["endFilter", "endSearch", "jumpAround", "changeView"],
    "a seek whose All was the replacement's read on after the change");
  assert.deepStrictEqual(opening.status, ["Loading the message…", "Not in this view — opening All…"]);
});

test("`#3469`: a standing query isn't asked until the config applies, and then exactly once", async () => {
  const { mountOlderWalks } = CHANNEL_VIEW;
  const { createServerSearch } = await moduleForTests("src/core/search/index.ts");
  // The real search owner, so "the gate didn't poison the key" is the
  // owner's own same-key rule answering, not a double's.
  const timers = new Map();
  let next = 1;
  const clock = {
    setTimeout: (run, ms) => { timers.set(next, { run, ms }); return next++; },
    clearTimeout: (handle) => { timers.delete(handle); },
    fire: () => { const due = [...timers.values()]; timers.clear(); for (const { run } of due) run(); },
  };
  let asked = 0;
  const owner = createServerSearch({
    clock, pathFor: () => "/search",
    fetchAnswer: async () => { asked += 1; return { hits: [], scopes: [], resume_below_ms: null }; },
    render: () => {}, guard: (fn) => { fn(); },
  });
  const elements = new Map();
  const element = (id) => {
    if (!elements.has(id)) {
      const attrs = new Map();
      elements.set(id, {
        id, children: [], hidden: true, disabled: false, textContent: "", className: "", checked: false,
        scrollTop: 0, clientHeight: 100, clientWidth: 300, style: {},
        getAttribute: (k) => (attrs.has(k) ? attrs.get(k) : null),
        setAttribute: (k, v) => attrs.set(k, String(v)),
        removeAttribute: (k) => attrs.delete(k),
        hasAttribute: (k) => attrs.has(k),
        toggleAttribute: (k, on) => { if (on) attrs.set(k, ""); else attrs.delete(k); },
        replaceChildren() { this.children = []; },
        getBoundingClientRect: () => ({ top: 0, bottom: 100, height: 100, left: 0, right: 300 }),
      });
    }
    return elements.get(id);
  };
  let applied = false;
  const gathers = [];
  const column = { searchWalk: null, searchNote: null, searched: null };
  const walks = mountOlderWalks({
    el: element, leftEl: element,
    selection: () => ({ view: "main", threadId: null }), selectedChannelId: () => "C1",
    channelContextKey: () => "ctx", viewKey: (view = "main") => view,
    olderPages: () => ({ moreAbove: false, cursor: null, inFlight: false, step: null }),
    channelStore: { current: () => ({ channel: "C1", scope: null, views: new Map(), messages: [], threads: [] }) },
    providerFacts: { threading: () => true }, readModes: { hiding: () => false, mode: () => "show" },
    searchField: { open: () => true, query: () => "kestrel", links: () => false },
    searchIdentity: (q) => q, searchTyped: () => true, filterKey: () => "filter",
    linkKindsHidden: () => [], authorChoosing: () => "everyone", pinsOnly: () => false,
    readRunsSuspended: () => false, screensView: () => "discord", screensScreen: () => "main",
    columnWork: { active: () => column, side: () => false },
    columns: { main: column, side: { ...column, mode: "list" } },
    sideShowing: () => false, inColumn: (_c, fn) => fn(),
    columnSteps: () => ({ pause: () => {}, resume: () => {} }),
    filterChanges: { walking: () => false }, replyJumpCurrent: () => 0,
    endFilterWalk: () => {}, readerActed: () => {}, guardQuietly: (fn) => fn,
    renderJumpNewest: () => {}, applySearch: () => {},
    preservingScroll: (mutate) => mutate(), toPosition: () => {}, setStatus: () => {},
    walkCursorOwed: () => false, loadOlder: async () => {}, pullFingerDown: () => false,
    idsOf: () => [], rowMessages: () => [], rowDay: () => 0,
    plainReach: { saved: () => false, gapFrom: () => null },
    replyTally: () => ({ threads: new Map() }), threadPresenceAny: () => false,
    chatServiceOf: () => "vibe-talk", serverSearchOwner: owner,
    // An older server says no scope at all: the gate is the config, so this
    // search still asks once the config applies and reads the refusal.
    serverFactsTokenScope: () => "", serverCopyOpen: () => true,
    historyReadToStart: () => false, keepingCardPlace: (change) => change(),
    api: async () => ({}), channelName: () => "chan", channelDirectoryChannels: () => [],
    jumpToMessageLink: () => {}, messageBody: () => ({}), heldMessagesById: () => new Map(),
    markSearchHits: () => {}, searchParsed: () => ({ terms: [] }),
    gathering: { stop: () => {}, start: async (c) => { gathers.push(c); }, state: () => ({ channel: "", failed: "", state: null }) },
    searchFurtherRunning: () => false,
    repliesWalks: { current: () => null, search: () => {}, end: () => {}, holds: () => false, noteFor: () => "", forgetNote: () => {} },
    sideCardsShown: () => true, layoutColumnsShown: () => false, sidePaneValue: null,
    lastPaneCurrent: () => null, configApplied: () => applied,
  });
  // Whatever render asks before the proof — the deferred full pass, the
  // mark timer — registers no key and arms nothing. The cards don't offer
  // their walk either, and a stale gathering press sends nothing.
  walks.scheduleServerSearch();
  walks.scheduleServerSearch();
  walks.renderServerSearch();
  assert.equal(owner.state().key, "", "the gate registered the query it stood down");
  assert.equal(timers.size, 0);
  assert.equal(walks.repliesSearchOffered(), false, "the cards offered a walk before the proof");
  await walks.searchFurtherPressed();
  assert.deepStrictEqual(gathers, [], "a gathering was asked for before the proof");
  // The proof's channel read redraws the tools: the same query asks once,
  // and later renders see its own key and ask nothing more.
  applied = true;
  assert.equal(walks.repliesSearchOffered(), true);
  walks.scheduleServerSearch();
  walks.scheduleServerSearch();
  assert.notEqual(owner.state().key, "");
  clock.fire();
  await new Promise((done) => setImmediate(done));
  walks.scheduleServerSearch();
  clock.fire();
  await new Promise((done) => setImmediate(done));
  assert.equal(asked, 1, "the standing query wasn't asked exactly once after the proof");
  await walks.searchFurtherPressed();
  assert.deepStrictEqual(gathers, ["C1"]);
});


test("`#3469`: a pull whose read lost the credential reports no refresh at either end", async () => {
  const { createPullToRefresh, PULL_ARM_PX } = CHANNEL_VIEW;
  const affordance = { hidden: true, attrs: {}, style: { setProperty() {} }, textContent: "",
    setAttribute(name, value) { this.attrs[name] = value; }, getAttribute(name) { return this.attrs[name] ?? null; } };
  // What the clear and a recovery after it leave behind, staged at its
  // worst: the rows gone at the top, and at the foot a freshness current
  // since the release with a different newest row. Either one read as a
  // result for this pull before the answer was looked at.
  let atEnd = false;
  let answer = false;
  let newest = "m1";
  let freshAt = 0;
  const said = [];
  const pull = createPullToRefresh({
    byId: () => affordance, scrollArea: () => ({ scrollTop: 0 }), onChannelList: () => true,
    inChannelView: () => true, atBottom: () => atEnd, fetchInFlight: () => false,
    olderInFlight: () => false, takeDeferredOlder: () => {}, undeferOlder: () => {},
    loadDiscord: async () => answer, newestId: () => newest,
    setStatus: (text) => said.push(text), channelContextKey: () => "C",
    freshness: () => ({ freshness: "fresh", freshAt }), renderFreshness: () => {},
  });
  const touch = (y) => ({ touches: [{ clientX: 10, clientY: y }], target: null });
  pull.pullStart(touch(100));
  pull.pullMove(touch(100 + PULL_ARM_PX));
  newest = null;
  await pull.pullEnd();
  assert.deepStrictEqual(said, [], "a cleared page was told nothing new had arrived");
  assert.deepStrictEqual([affordance.hidden, affordance.attrs["data-state"]], [true, "idle"]);

  atEnd = true;
  newest = "m2";
  pull.pullStart(touch(100));
  pull.pullMove(touch(100 - PULL_ARM_PX));
  freshAt = Date.now() + 1000;
  await pull.pullEnd();
  assert.deepStrictEqual([affordance.hidden, affordance.attrs["data-state"], affordance.textContent],
    [true, "idle", ""], "Updated was stamped for a read this pull never made");

  // The credential standing, the same freshness is still a result.
  answer = true;
  pull.pullStart(touch(100));
  pull.pullMove(touch(100 - PULL_ARM_PX));
  await pull.pullEnd();
  assert.equal(affordance.attrs["data-state"], "done");
  assert.match(affordance.textContent, /^Updated /);
  pull.renderPull(null);
});

test("`#3469`: thread hues forget the server's colours and its offer, keeping what the device drew", async () => {
  const { createThreadHues, THREAD_HUES_KEY, THREAD_HUES_SEEDED_KEY } = CHANNEL_VIEW;
  const make = () => {
    const store = new Map();
    const posts = [];
    const hues = createThreadHues({
      storage: { getItem: (key) => store.get(key) ?? null, setItem: (key, value) => store.set(key, value),
        removeItem: (key) => store.delete(key) },
      now: () => 1000, channelRecord: () => ({ provider: "slack" }), selected: () => "C1",
      writeToken: () => true, held: () => ({ channel: "C1", threads: [], messages: [] }),
      timeOf: () => NaN, threadOf: () => null,
      post: (where, offered) => new Promise((resolve) => posts.push({ where, offered, resolve })),
    });
    return { hues, store, posts };
  };
  const turn = () => new Promise((resolve) => setImmediate(resolve));
  const scope = JSON.stringify(["slack", "C1"]);

  // The server's map is the sharp edge: its first colour stands, so the
  // replacement's different one has to be taken after the forget. What
  // the device drew stands beside it as a fallback, server colours it
  // stored as drawn included.
  const drawn = make();
  const fallback = drawn.hues.hue("T1");
  drawn.hues.hue("T2");
  await turn();
  drawn.hues.noteServerIn([{ thread: { id: "T2", hue: 33 } }], [], "C1");
  drawn.hues.noteServerIn([{ thread: { id: "T2", hue: 99 } }], [], "C1");
  assert.equal(drawn.hues.hue("T2"), 33, "fixture: the first server colour didn't stand");
  const seeding = drawn.hues.seed("C1");
  drawn.posts[0].resolve({ hues: { T2: 33 } });
  await seeding;
  assert.ok(JSON.parse(drawn.store.get(THREAD_HUES_SEEDED_KEY)).scopes[scope] !== undefined);
  await drawn.hues.seed("C1");
  assert.equal(drawn.posts.length, 1, "fixture: a seeded scope was offered again in one load");
  drawn.hues.forget();
  assert.equal(drawn.store.has(THREAD_HUES_SEEDED_KEY), false, "the seeded record stood in storage");
  assert.equal(JSON.parse(drawn.store.get(THREAD_HUES_KEY)).channels[scope].T1[0], fallback,
    "what the device drew went with the credential");
  drawn.hues.noteServerIn([{ thread: { id: "T2", hue: 99 } }], [], "C1");
  assert.equal(drawn.hues.hue("T2"), 99, "the old server colour refused the replacement's");
  assert.equal(drawn.hues.hue("T1"), fallback, "an uncoloured thread lost its remembered colour");
  // And the replacement can offer, which the seeded record in storage
  // would have stopped on its own. (The draw above owes a save; the
  // offer reads storage, so nothing here waits on it.)
  const reoffer = drawn.hues.seed("C1");
  assert.equal(drawn.posts.length, 2, "the replacement never offered its colours");
  drawn.posts[1].resolve({ hues: {} });
  await reoffer;

  // An offer already on the wire when the forget runs: its answer puts
  // no colours back, marks nothing seeded, and takes down no entry but
  // its own, so the replacement's offer still holds its readers.
  const late = make();
  late.hues.hue("T1");
  await turn();
  const first = late.hues.seed("C1");
  assert.equal(late.posts.length, 1);
  late.hues.forget();
  const second = late.hues.seed("C1");
  assert.equal(late.posts.length, 2, "the tried record blocked the replacement's offer");
  late.posts[0].resolve({ hues: { T1: 17 } });
  await first;
  assert.equal(late.store.has(THREAD_HUES_SEEDED_KEY), false,
    "a forgotten offer marked its scope seeded behind the replacement");
  assert.notEqual(late.hues.hue("T1"), 17, "a forgotten offer adopted the old server's colour");
  const shared = late.hues.seed("C1");
  assert.equal(late.posts.length, 2,
    "the forgotten offer took down the replacement's entry, and a third offer went out");
  late.posts[1].resolve({ hues: { T1: 99 } });
  await Promise.all([second, shared]);
  assert.equal(late.hues.hue("T1"), 99);
  assert.ok(JSON.parse(late.store.get(THREAD_HUES_SEEDED_KEY)).scopes[scope] !== undefined);

  // A save the draw owed goes with the forget rather than writing the
  // old credential's last thread into the device's memory.
  const owed = make();
  owed.hues.hue("T9");
  owed.hues.forget();
  await turn();
  assert.equal(owed.store.has(THREAD_HUES_KEY), false, "the owed save ran behind the clear");
});

test("`#3469`: a picker read a forget overtook reads no older or pinned page for the page it left", async () => {
  const { createThreadList } = CHANNEL_VIEW;
  const summaries = (count, from = 0) => Array.from({ length: count }, (_, at) => ({
    id: `t${from + at}`, reply_count: 1,
    updated_at: new Date(1700000000000 - (from + at) * 1000).toISOString(),
  }));
  const canonOf = (threads, more) => ({ scope: null, channel: "C1", threads, messages: [],
    views: new Map([["threads", { more, cursor: null, floor: null }]]) });
  const harness = (threads, more) => {
    const page = forgetPage();
    const fetches = [];
    const pinned = [];
    const state = { canon: canonOf(threads, more) };
    const known = {
      byId: page.byId, leftById: page.byId, inThisColumn: (fn) => fn, side: () => false,
      threading: () => true, currentCanon: () => state.canon, selectedChannelId: () => "C1",
      selection: () => ({ view: "main", threadId: null, thread: null, origin: "main" }),
      pendingThreadTimes: () => new Map(), messageText: () => "", timeOf: () => 0,
      sideColumnUp: () => false, renderSideColumn: () => {}, threadListOffered: () => true,
      layoutFit: () => false, layoutColumns: () => false, layoutThreadList: () => false,
      threadsViewKey: () => "threads", pageLimit: 50, replyTally: () => ({}),
      sideCardUnread: () => "", threadIsRead: () => false, threadHue: () => "210",
      rootOverflowsCard: () => false, setTextIfChanged: (el, text) => { el.textContent = text; },
      fetchTimeline: (path) => new Promise((resolve, reject) => fetches.push({ path, resolve, reject })),
      foldTimelinePage: () => {}, refreshFailed: () => false,
      readThreadPins: async () => ({ records: [] }),
      readPinnedThreads: (channel, before) => new Promise((resolve, reject) => pinned.push({ channel, before, resolve, reject })),
      clock: { setTimeout: () => 1, clearTimeout: () => {} }, streamAttached: () => false,
      guardQuietly: (run) => run,
      // Optional owners stay absent, so no proxy answer offers a surface.
      openTranscripts: undefined, transcriptsOpen: undefined, closeTranscripts: undefined,
      holdingPendingReply: undefined, renderSearchScope: undefined, renderChannelRows: undefined,
      drawThreadsPage: undefined,
    };
    const deps = new Proxy(known, { get: (target, name) => (name in target ? target[name] : () => undefined) });
    const owner = createThreadList(deps);
    const popup = () => page.document.documentElement.children[0];
    const find = (wanted) => popup().all().find((one) => one.getAttribute && wanted(one));
    return { page, fetches, pinned, state, owner, popup,
      back: () => find((one) => one.getAttribute("aria-label") === "Older threads"),
      toggle: () => find((one) => one.className === "thread-picker-pinned-toggle"),
      label: () => find((one) => one.className === "thread-picker-pagelabel")?.textContent };
  };
  const was = { document: globalThis.document, window: globalThis.window };
  try {
    // A short unfiltered page, which is the case that reads on: the walk
    // itself lands nothing, and the recovery beside it leaves the store
    // fuller than the loop counted but still short, so an unguarded loop
    // takes that for its own progress and reads another older page for a
    // picker nobody holds.
    const older = harness(summaries(4), true);
    globalThis.document = older.page.document;
    globalThis.window = { document: older.page.document, scrollY: 0, scrollX: 0 };
    older.owner.renderThreadSelect();
    older.page.byId("thread-select").fire("pointerdown");
    await forgetSettle();
    assert.equal(older.label(), "Page 1", "fixture: the picker didn't open on its first page");
    older.back().fire("click");
    await forgetSettle();
    assert.equal(older.fetches.length, 1, "fixture: Back read no older page");
    older.owner.forgetReadState("credential");
    older.state.canon = canonOf(summaries(6, 20), true);
    older.owner.renderThreadSelect();
    older.fetches[0].resolve({ has_more: true, next_before: "gone", messages: [], threads: [] });
    await forgetSettle();
    assert.equal(older.fetches.length, 1,
      "the forgotten loop read another older page under the replacement");
    older.page.byId("thread-select").fire("pointerdown");
    await forgetSettle();
    assert.equal(older.label(), "Page 1", "the standing picker wasn't left on its own first page");

    // The pinned filter, reopened on its second page, so the refresh
    // walks two pages and a forget inside the first leaves a second
    // still to ask for. Same channel throughout, which is why the
    // channel test that stood here couldn't see it.
    const held = harness(summaries(2), false);
    globalThis.document = held.page.document;
    globalThis.window = { document: held.page.document, scrollY: 0, scrollX: 0 };
    held.owner.renderThreadSelect();
    held.page.byId("thread-select").fire("pointerdown");
    await forgetSettle();
    held.toggle().fire("click");
    await forgetSettle();
    assert.equal(held.pinned.length, 1, "fixture: the filter read no pinned page");
    held.pinned[0].resolve({ threads: summaries(2), has_more: true, next_before: "c1", total: 16, revision: 1 });
    await forgetSettle();
    held.back().fire("click");
    await forgetSettle();
    held.pinned[1].resolve({ threads: summaries(1, 9), has_more: false, next_before: null, total: 16, revision: 1 });
    await forgetSettle();
    assert.equal(held.label(), "Page 2 of 2", "fixture: Back didn't turn to the pinned second page");
    held.page.byId("thread-select").fire("pointerdown");
    held.page.byId("thread-select").fire("pointerdown");
    await forgetSettle();
    assert.equal(held.pinned.length, 3, "fixture: reopening didn't refresh the kept page");
    assert.equal(held.pinned[2].before, null);
    held.owner.forgetReadState("credential");
    held.state.canon = canonOf(summaries(2, 20), false);
    held.owner.renderThreadSelect();
    held.pinned[2].resolve({ threads: summaries(2), has_more: true, next_before: "gone", total: 16, revision: 1 });
    await forgetSettle();
    assert.equal(held.pinned.length, 3,
      "the forgotten refresh walked its second pinned page under the replacement");
    assert.equal(held.popup().children[1].children.length, 0,
      "the forgotten refresh drew its pages back into the cleared pane");
  } finally {
    Object.assign(globalThis, was);
  }
});
