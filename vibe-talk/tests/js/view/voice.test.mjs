// The call owners can be constructed before the rest of the page is initialized. Their effects
// belong to explicit actions and initialization seams, not construction (#624 voice-page-modularity).

import { test } from "node:test";
import assert from "node:assert/strict";

import { moduleForTests } from "../../../web/build.mjs";

const VIEW_VOICE = await moduleForTests("src/view/voice/index.ts");

for (const name of ["createVoiceCall", "createVoiceTranscript", "createReadAloud"]) {
  test(`\`#624 voice-page-modularity\`: ${name} waits for explicit actions before reading dependencies or starting effects`, () => {
    const attempts = [];
    const refuse = (what) => () => {
      attempts.push(what);
      throw new Error(`construction reached ${what}`);
    };
    const unreadable = (what) => new Proxy({}, {
      get(_target, key) { return refuse(`${what}.${String(key)}`)(); },
    });
    const replacements = [
      [globalThis, "document", unreadable("document")],
      [globalThis, "window", unreadable("window")],
      [globalThis, "setTimeout", refuse("setTimeout")],
      [globalThis, "setInterval", refuse("setInterval")],
      [globalThis, "requestAnimationFrame", refuse("requestAnimationFrame")],
      [globalThis, "fetch", refuse("fetch")],
      [Date, "now", refuse("Date.now")],
      [Math, "random", refuse("Math.random")],
    ];
    const saved = replacements.map(([object, key]) => Object.getOwnPropertyDescriptor(object, key));
    try {
      for (const [object, key, value] of replacements) {
        Object.defineProperty(object, key, { configurable: true, writable: true, value });
      }
      const owner = VIEW_VOICE[name](unreadable("dependencies"));
      for (const key of Object.keys(owner)) {
        const held = owner[key];
        if (typeof held === "function") {
          assert.equal(owner[key], held, `${name}.${key} changed callback identity`);
        }
      }
      // An owner catching and hiding an eager failure is still an owner that ran too early.
      assert.deepEqual(attempts, [], "construction attempted an effect before its explicit action");
    } finally {
      replacements.forEach(([object, key], index) => {
        if (saved[index]) Object.defineProperty(object, key, saved[index]);
        else delete object[key];
      });
    }
  });
}

test("`#1587 autoplay-follow-scroll`: the band is the middle third; only a highlight outside it scrolls, centred; reduced motion jumps; a reader scroll pauses following until the highlight is back in the band or another read starts", () => {
  const { followBand, followDelta, followBehavior, inFollowBand, createFollowPause, topAlignDelta } = VIEW_VOICE;
  const band = followBand(0, 900);
  assert.deepEqual(band, { top: 300, bottom: 600 });
  assert.equal(inFollowBand(320, 500, band), true);
  assert.equal(inFollowBand(100, 200, band), false);
  assert.equal(followDelta(320, 500, band), 0, "a highlight in the band scrolled");
  assert.equal(followDelta(700, 760, band), 280, "a highlight below the band was not centred");
  assert.equal(followDelta(0, 60, band), -420, "a highlight above the band was not centred");
  // `#2721`: an autoplay advance lands top-aligned at the head, never centred.
  assert.equal(topAlignDelta(500, 108), 392, "a message below the head was not scrolled up to it");
  assert.equal(topAlignDelta(20, 108), -88, "a message above the head was not scrolled down to it");
  assert.equal(topAlignDelta(108, 108), 0, "a message already at the head scrolled");
  assert.equal(followBehavior(false), "smooth");
  assert.equal(followBehavior(true), "auto");
  const pause = createFollowPause();
  pause.noteOwnScroll();
  // A smooth follow makes a scroll event a frame, and every one is its own.
  for (let frame = 0; frame < 20; frame += 1) pause.noteScroll("m1");
  assert.equal(pause.paused("m1", false), false, "the follow's own scroll paused following");
  pause.readerHand();
  pause.noteScroll("m1");
  assert.equal(pause.paused("m1", false), true, "the reader's scroll during a follow did not pause it");
  pause.reset();
  pause.noteOwnScroll();
  pause.ownScrollLanded();
  pause.noteScroll("m1");
  assert.equal(pause.paused("m1", false), true, "the reader's scroll did not pause following");
  assert.equal(pause.paused("m1", true), false, "following stayed paused with the highlight back in the band");
  pause.noteScroll("m1");
  assert.equal(pause.paused("m2", false), false, "following stayed paused into the next read");
});

test("`reader-huge-msg-scroll`: a taller-than-port row starts at its top and its sentences follow downward only", () => {
  const { tallFollowDelta, inTallPort } = VIEW_VOICE;
  // Port 100..1000 (span 900). A huge row 3000 tall standing centred (top -1000):
  // its top aligns to the port's top, never its middle to the band's middle.
  assert.equal(tallFollowDelta(-1000, 2000, 100, 1000), -1100, "a huge row was not brought to its top");
  // A sentence wholly in the port is left alone wherever it stands.
  assert.equal(tallFollowDelta(120, 180, 100, 1000), 0, "a sentence near the top scrolled");
  assert.equal(tallFollowDelta(900, 960, 100, 1000), 0, "a sentence near the bottom scrolled");
  assert.equal(inTallPort(120, 180, 100, 1000), true);
  assert.equal(inTallPort(80, 180, 100, 1000), false, "a sentence cut at the top counted as in the port");
  // A sentence below the port lands a quarter down; one above aligns its top.
  assert.equal(tallFollowDelta(1200, 1260, 100, 1000), 875, "a sentence below the port did not land a quarter down");
  assert.equal(tallFollowDelta(40, 90, 100, 1000), -60, "a sentence above the port did not align its top");
  // A long sentence whose top stands above the quarter and whose foot leaves the
  // port is left alone: a quarter-down landing would scroll the list back up.
  assert.equal(tallFollowDelta(180, 1040, 100, 1000), 0, "a long sentence out of the foot scrolled back up");
  // Forward reading: each step's delta is never negative once the top is aligned,
  // even where a shorter sentence follows a taller one.
  let scroll = 0;
  let tops = [100, 350, 600, 840, 1090, 1330];
  for (const top of tops) {
    const delta = tallFollowDelta(top - scroll, top - scroll + 50, 100, 1000);
    assert.ok(delta >= 0, `the follow moved back up at sentence top ${top}: delta ${delta}`);
    scroll += delta;
  }
});

test("`#2527 read-start-follow-after-reader-scroll`: between Read and the read's start, a scroll with the reader's hand on the list cancels the start-follow; a page-made scroll does not; pause() pauses outright", () => {
  const { createStartScrollWatch, createFollowPause, SCROLL_KEYS } = VIEW_VOICE;
  const watch = createStartScrollWatch();
  // A page-made move (no hand first): the start-follow stands.
  watch.open("m1");
  watch.scrolled();
  assert.equal(watch.close("m1"), false, "a scroll with no reader's hand before it cancelled the start-follow");
  // The reader's hand, then the scroll it makes: cancelled.
  watch.open("m1");
  watch.readerHand();
  watch.scrolled();
  assert.equal(watch.close("m1"), true, "the reader's scroll in the start window did not cancel the start-follow");
  // A hand with no scroll (a wheel at the list's end) moved nothing.
  watch.open("m1");
  watch.readerHand();
  assert.equal(watch.close("m1"), false, "a hand that scrolled nothing cancelled the start-follow");
  // The window is per read: a newer read opens its own, and an older read's close is not it.
  watch.open("m1");
  watch.readerHand();
  watch.scrolled();
  watch.open("m2");
  assert.equal(watch.close("m2"), false, "a scroll in an earlier read's window cancelled the next read's start-follow");
  watch.open("m3");
  watch.readerHand();
  watch.scrolled();
  assert.equal(watch.close("m1"), false, "another read's close took this read's window");
  // Closed: nothing outside a window counts.
  watch.readerHand();
  watch.scrolled();
  assert.equal(watch.close("m3"), false, "a scroll after the window closed counted");
  for (const key of ["ArrowUp", "ArrowDown", "PageUp", "PageDown", "Home", "End", " "]) assert.ok(SCROLL_KEYS.has(key), `${key} does not scroll`);
  assert.ok(!SCROLL_KEYS.has("a"));
  const pause = createFollowPause();
  assert.equal(pause.isPausedFor("m1"), false);
  pause.pause("m1");
  assert.equal(pause.isPausedFor("m1"), true, "isPausedFor did not see the pause");
  assert.equal(pause.isPausedFor("m2"), false, "isPausedFor saw another read's pause");
  assert.equal(pause.paused("m1", false), true, "pause() did not pause following");
  assert.equal(pause.paused("m1", true), false, "following stayed paused with the light back in the band");
});

test("`#2003 vibe-talk-read-starts-on-screen`: the first meaningful visible item starts the read; a sliver does not", () => {
  const { firstMeaningfulVisible, MEANINGFUL_VISIBLE_PX } = VIEW_VOICE;
  assert.equal(MEANINGFUL_VISIBLE_PX, 40);
  const band = { top: 100, bottom: 700 };
  // A 10px sliver of the first item, then one fully showing: the second starts.
  assert.equal(firstMeaningfulVisible([{ top: 0, bottom: 110 }, { top: 110, bottom: 300 }], band), 1,
    "a sliver of the top item counted as the start");
  // Forty pixels of a tall item showing counts, though most of it is below.
  assert.equal(firstMeaningfulVisible([{ top: 650, bottom: 1400 }], band), 0,
    "forty visible pixels of a tall item did not count");
  // A short item counts by half of itself, under the pixel floor.
  assert.equal(firstMeaningfulVisible([{ top: 90, bottom: 120 }], band), 0,
    "half of a short item showing did not count");
  assert.equal(firstMeaningfulVisible([{ top: 80, bottom: 110 }], band), -1,
    "under half of a short item counted");
  // Nothing in the band, and an empty list, start nothing.
  assert.equal(firstMeaningfulVisible([{ top: 800, bottom: 900 }], band), -1);
  assert.equal(firstMeaningfulVisible([], band), -1);
});

test("`#886 voice-page-autoplay`: off by default and kept; forward, a read heard to its end goes on to the next unread row below it in its view, and stops at the end or when halted", async () => {
  const { createAutoplay, AUTOPLAY_WORDS } = VIEW_VOICE;
  const nodes = {};
  const node = (id) => (nodes[id] ||= { attributes: {}, hidden: true, textContent: "", title: "",
    getAttribute(name) { return this.attributes[name] ?? null; },
    setAttribute(name, value) { this.attributes[name] = value; } });
  const toggle = node("read-autoplay");
  const label = node("autoplay-toggle-label");
  const row = (id, { read = false, card = false, threadRead = false, ids = card ? [] : [id], root = null } = {}) => ({
    id, read, ids, isConnected: true, ...(root ? { cardRoot: { id: root } } : {}),
    getAttribute: (name) => (name === "data-id" ? id : null),
    hasAttribute: (name) => (name === "data-card" ? card : name === "data-thread-read" ? threadRead : false),
  });
  const main = [row("1"), row("2", { read: true }), row("3"), row("4", { ids: ["4", "5"] }), row("6", { read: true })];
  // A card's own id is its thread's; it reads its thread's first message, whose id a chat service may write otherwise.
  const cards = [row("t1", { card: true, root: "r1" }), row("t2", { card: true, threadRead: true, root: "r2" }), row("t3", { card: true, root: "r3" })];
  const panes = { main, cards };
  let order = ["main", "cards"];
  let stored = "off";
  const kept = [];
  const read = [];
  const advances = [];
  const said = [];
  const archived = Promise.resolve();
  const autoplay = createAutoplay({
    byId: node,
    stored: () => stored,
    keep: (mode) => kept.push(mode),
    panes: () => order,
    paneRows: (pane) => panes[pane],
    idsOf: (one) => one.ids,
    rowIsRead: (one) => one.read,
    paneRowFor: (pane, id, card) => panes[pane].find((one) => one.id === id && one.hasAttribute("data-card") === card) || null,
    read: (one, advance) => { advances.push(advance === true); read.push(one.redrawn ? `${one.id} redrawn` : one.id); },
    setStatus: (text) => said.push(text),
  });
  autoplay.render();
  assert.deepStrictEqual([autoplay.mode(), toggle.attributes["aria-pressed"], label.textContent], ["off", "false", AUTOPLAY_WORDS.off]);
  assert.equal(autoplay.nextAfter(["1"]), null, "off, a read went on");
  autoplay.setMode("forward");
  assert.deepStrictEqual([kept, toggle.attributes["aria-pressed"], label.textContent], [["forward"], "true", "Autoplay ↓"]);
  stored = "off";
  assert.equal(autoplay.mode(), "forward", "the choice made here was lost to the storage's answer");
  // Below the read, skipping what is read: 1 goes on to 3, past the read 2.
  assert.equal(autoplay.nextAfter(["1"])(archived), true);
  assert.deepStrictEqual(read, ["3"]);
  // A combined row read as its messages: 4 and 5 go on past the read 6 to nothing below. Older
  // unread stand above, so `#3220`'s banner offers the turn at once and the status line gives way;
  // nothing unread either way still says so there, which the `#3220` test below covers.
  const end = autoplay.nextAfter(["4", "5"]);
  assert.equal(end(archived), false, "past the last unread a read went on");
  assert.equal(node("autoplay-turn").hidden, false, "the end of a forward sweep raised no banner");
  assert.deepStrictEqual(said, [""], "the status line said over the banner");
  await archived;
  // The message read is found as one of a combined row's messages too: 5 is in 4's row, and goes on to nothing.
  assert.equal(autoplay.nextAfter(["5"])(archived), false);
  // In the thread list, a card found by its thread's first message, on to the next card with unread replies.
  assert.equal(autoplay.nextAfter(["r1"])(archived), true);
  assert.deepStrictEqual(read, ["3", "t3"], "a card's read did not go on past the card whose thread is read");
  // The pane the reader works in first: the same id in two panes goes on in the first.
  panes.cards.unshift(row("3"));
  order = ["cards", "main"];
  autoplay.nextAfter(["3"])(archived);
  order = ["main", "cards"];
  // Halted (Hang up): the read in progress goes on to nothing, once; the next read goes on again.
  autoplay.halt("1");
  assert.equal(autoplay.nextAfter(["1"]), null, "a halted read went on");
  autoplay.nextAfter(["1"])(archived);
  // A halt for another read leaves this one going on; Stop's forgets one.
  autoplay.halt("9");
  autoplay.nextAfter(["1"])(archived);
  autoplay.halt("1");
  autoplay.halt(null);
  autoplay.nextAfter(["1"])(archived);
  // Found again after the archive redrew the list: the new row for the same id is the one read.
  const going = autoplay.nextAfter(["1"]);
  panes.main[2] = { ...row("3"), redrawn: true };
  going(archived);
  assert.deepStrictEqual(read, ["3", "t3", "t1", "3", "3", "3", "3 redrawn"], "a read went on to the wrong row");
  // A row gone from the page by the time it is read: nothing read, and the caller told so.
  const gone = autoplay.nextAfter(["1"]);
  const [left] = panes.main.splice(2, 1);
  left.isConnected = false;
  assert.equal(gone(archived), false, "a row gone from the page was read, or the caller was told a read started");
  assert.equal(read.length, 7, "a row gone from the page was read");
  // `#2721`: every read autoplay goes on to is threaded as an advance, so its landing top-aligns.
  assert.deepStrictEqual(advances, [true, true, true, true, true, true, true], "an autoplay read was not threaded as an advance");
  autoplay.setMode("off");
  assert.deepStrictEqual([kept, toggle.attributes["aria-pressed"], label.textContent], [["forward", "off"], "false", "Autoplay"]);
});

test("`#3220 vibe-talk-reverse-autoplay`: one three-way toggle cycles off, forward and reverse, reverse reads the nearest unread above, and either end offers one click the other way", async () => {
  const { createAutoplay } = VIEW_VOICE;
  const nodes = {};
  const node = (id) => (nodes[id] ||= { attributes: {}, hidden: true, textContent: "", title: "",
    getAttribute(name) { return this.attributes[name] ?? null; },
    setAttribute(name, value) { this.attributes[name] = value; } });
  const row = (id, { read = false, card = false, threadRead = false, ids = card ? [] : [id], root = null } = {}) => ({
    id, read, ids, isConnected: true, ...(root ? { cardRoot: { id: root } } : {}),
    getAttribute: (name) => (name === "data-id" ? id : null),
    hasAttribute: (name) => (name === "data-card" ? card : name === "data-thread-read" ? threadRead : false),
  });
  // 1, a read 2, 3, 4, a read 5 and 6, oldest first, as the list draws them.
  const panes = { main: [row("1"), row("2", { read: true }), row("3"), row("4"), row("5", { read: true }), row("6")],
    cards: [row("t1", { card: true, root: "r1" }), row("t2", { card: true, threadRead: true, root: "r2" }),
      row("t3", { card: true, root: "r3" })] };
  const kept = [];
  const read = [];
  const said = [];
  const archived = Promise.resolve();
  const autoplay = createAutoplay({
    byId: node,
    stored: () => "off",
    keep: (mode) => kept.push(mode),
    panes: () => ["main", "cards"],
    paneRows: (pane) => panes[pane],
    idsOf: (one) => one.ids,
    rowIsRead: (one) => one.read,
    paneRowFor: (pane, id, card) => panes[pane].find((one) => one.id === id && one.hasAttribute("data-card") === card) || null,
    read: (one, advance) => read.push([one.id, advance === true]),
    setStatus: (text) => said.push(text),
  });
  const state = () => [autoplay.mode(), node("read-autoplay").textContent,
    node("read-autoplay").attributes["aria-pressed"], node("read-autoplay").attributes["data-autoplay"],
    node("autoplay-toggle-label").textContent];
  autoplay.render();
  assert.deepStrictEqual(state(), ["off", "Auto", "false", "off", "Autoplay"]);
  // One button, three states, and the arrow points the way the sweep runs down or up the list.
  autoplay.cycle();
  assert.deepStrictEqual(state(), ["forward", "Auto ↓", "true", "forward", "Autoplay ↓"]);
  autoplay.cycle();
  assert.deepStrictEqual(state(), ["reverse", "Auto ↑", "true", "reverse", "Autoplay ↑"]);
  assert.match(node("read-autoplay").attributes["aria-label"], /reverse/, "the name does not say which way autoplay runs");
  autoplay.cycle();
  assert.deepStrictEqual(state(), ["off", "Auto", "false", "off", "Autoplay"]);
  assert.deepStrictEqual(kept, ["forward", "reverse", "off"], "the choice was not kept as it cycled");

  // Reverse: the nearest unread ABOVE, skipping read rows, cards by their thread too.
  autoplay.setMode("reverse");
  assert.equal(autoplay.nextAfter(["6"])(archived), true);
  assert.equal(autoplay.nextAfter(["3"])(archived), true);
  assert.equal(autoplay.nextAfter(["r3"])(archived), true);
  assert.deepStrictEqual(read, [["4", true], ["1", true], ["t1", true]],
    "reverse did not read the nearest unread above, as an advance");
  // The oldest end: unread stand below, so the banner offers the symmetric turn forwards.
  assert.equal(autoplay.nextAfter(["1"])(archived), false, "past the oldest unread a read went on");
  assert.equal(node("autoplay-turn").hidden, false, "the oldest end raised no banner");
  assert.equal(node("autoplay-turn-title").textContent, "↓ Play forwards");
  assert.equal(node("autoplay-turn-words").textContent, "Nothing unread above · 3 unread below");
  assert.deepStrictEqual(said, [""], "the status line was not cleared for the banner it shares its place with");
  // One click switches the mode and keeps playing, from the nearest unread below the message just heard.
  autoplay.goOtherWay();
  assert.deepStrictEqual([autoplay.mode(), node("autoplay-turn").hidden, read.at(-1)],
    ["forward", true, ["3", true]], "the turn did not switch to forward and read on");

  // The owner's case: a forward sweep runs out below, with older unread still above.
  assert.equal(autoplay.nextAfter(["6"])(archived), false);
  assert.equal(node("autoplay-turn-title").textContent, "↑ Play backwards");
  assert.equal(node("autoplay-turn-words").textContent, "Nothing unread below · 3 unread above");
  // Found again at the click: the finished row may have gone (Hide read), and the offer still reads its target.
  panes.main = panes.main.filter((one) => one.id !== "6");
  autoplay.goOtherWay();
  assert.deepStrictEqual([autoplay.mode(), read.at(-1)], ["reverse", ["4", true]],
    "the turn backwards did not keep playing from the nearest unread above");

  // An offer goes away when it's dismissed, when another read starts, and when the mode cycles.
  autoplay.setMode("forward");
  panes.main.push(row("6"));
  autoplay.nextAfter(["6"])(archived);
  autoplay.dismissTurn();
  assert.equal(node("autoplay-turn").hidden, true);
  autoplay.nextAfter(["6"])(archived);
  autoplay.readStarted();
  assert.equal(node("autoplay-turn").hidden, true, "a fresh read left a stale offer standing");
  autoplay.nextAfter(["6"])(archived);
  autoplay.cycle();
  assert.equal(node("autoplay-turn").hidden, true, "cycling the toggle left the offer standing");
  const before = read.length;
  autoplay.goOtherWay();
  assert.equal(read.length, before, "the banner's act with no offer read something");

  // Nothing unread either way: no banner, because there's nothing to offer, and the status line says so.
  autoplay.setMode("forward");
  for (const one of panes.main) one.read = one.id !== "6";
  assert.equal(autoplay.nextAfter(["6"])(archived), false);
  assert.equal(node("autoplay-turn").hidden, true, "a banner offered a turn toward nothing");
  await archived;
  assert.equal(said.at(-1), "Autoplay: nothing unread below.");
  // A halted read (Hang up) ends no sweep, so it raises nothing either.
  for (const one of panes.main) one.read = false;
  autoplay.halt("6");
  assert.equal(autoplay.nextAfter(["6"]), null);
  assert.equal(node("autoplay-turn").hidden, true);
});

test("`#2623 vibe-talk-autoplay-back-to-previous-message`: the trail keeps finished reads newest-last for Back, capped, and only while autoplay is on", () => {
  const { createAutoplay, AUTOPLAY_HISTORY_LIMIT } = VIEW_VOICE;
  const nodes = {};
  const autoplay = createAutoplay({
    byId: (id) => (nodes[id] ||= { attributes: {}, hidden: true, textContent: "", title: "",
      getAttribute(name) { return this.attributes[name] ?? null; },
      setAttribute(name, value) { this.attributes[name] = value; } }),
    stored: () => "off",
    keep: () => {},
    panes: () => [],
    paneRows: () => [],
    idsOf: () => [],
    rowIsRead: () => true,
    paneRowFor: () => null,
    read: () => {},
    setStatus: () => {},
  });
  const ended = (block) => ({ part: 0, block, chunk: null });
  // `#3239`: what was read is kept, autoplay or not, and Forward returns
  // where Back left.
  autoplay.rememberFinished(["0"], ended(3));
  assert.deepStrictEqual(autoplay.takePrevious(), { parts: ["0"], at: { part: 0, block: 3, chunk: null, heardMs: 0 } });
  autoplay.rememberForward(["now"], ended(1));
  assert.deepStrictEqual(autoplay.takeForward(), { parts: ["now"], at: { part: 0, block: 1, chunk: null } });
  assert.equal(autoplay.takeForward(), null);
  // Two Backs then two Forwards: finishing the middle read keeps the redo.
  autoplay.rememberForward(["c"], ended(0));
  autoplay.rememberForward(["b"], ended(0));
  autoplay.rememberFinished(["b"], ended(2));
  assert.equal(autoplay.takeForward().parts[0], "b");
  assert.equal(autoplay.takeForward().parts[0], "c");
  autoplay.takePrevious();
  autoplay.setMode("reverse");
  // Newest last, taken newest first, each with the last chunk it ended on.
  const first = ["1"];
  autoplay.rememberFinished(first, ended(3));
  autoplay.rememberFinished(["2", "3"], { part: 1, block: 0, chunk: 4 });
  first.push("mutated");
  assert.deepStrictEqual(autoplay.takePrevious(), { parts: ["2", "3"], at: { part: 1, block: 0, chunk: 4, heardMs: 0 } });
  assert.deepStrictEqual(autoplay.takePrevious(), { parts: ["1"], at: { part: 0, block: 3, chunk: null, heardMs: 0 } }, "the kept read changed with its caller's array");
  assert.equal(autoplay.takePrevious(), null, "an empty trail gave Back somewhere to go");
  // A place is whole chunks, never before the first; an empty read is no step.
  autoplay.rememberFinished([], ended(5));
  autoplay.rememberFinished(["4"], { part: -2, block: -1, chunk: null });
  autoplay.rememberFinished(["5"], { part: 0, block: 2.9, chunk: null });
  assert.deepStrictEqual(autoplay.takePrevious(), { parts: ["5"], at: { part: 0, block: 2, chunk: null, heardMs: 0 } });
  assert.deepStrictEqual(autoplay.takePrevious(), { parts: ["4"], at: { part: 0, block: 0, chunk: null, heardMs: 0 } });
  // Nothing but Back and the cap shortens the trail: a halt leaves it standing.
  autoplay.rememberFinished(["6"], ended(1));
  autoplay.halt("6");
  assert.deepStrictEqual(autoplay.takePrevious(), { parts: ["6"], at: { part: 0, block: 1, chunk: null, heardMs: 0 } }, "a halt cleared the trail");
  // Past the cap the oldest falls off; the walk back is the newest `AUTOPLAY_HISTORY_LIMIT`.
  for (let at = 0; at < AUTOPLAY_HISTORY_LIMIT + 3; at += 1) autoplay.rememberFinished([`m${at}`], ended(at));
  const walked = [];
  for (let entry = autoplay.takePrevious(); entry !== null; entry = autoplay.takePrevious()) walked.push(entry.parts[0]);
  assert.deepStrictEqual(walked, Array.from({ length: AUTOPLAY_HISTORY_LIMIT }, (_, at) => `m${AUTOPLAY_HISTORY_LIMIT + 2 - at}`),
    "the trail kept more than its cap, or dropped the newest");
});

test("`#624 voice-page-modularity`: the read-aloud controls reach the act each names in the page's order, Read is Pause, Stop or the mode by the read's state, and come down again", () => {
  const { mountReadControls } = VIEW_VOICE;
  const log = [];
  const nodes = {};
  const target = (id) => (nodes[id] ||= { id, listeners: [],
    addEventListener(type, listener) { this.listeners.push({ type, listener }); log.push(`listen ${id} ${type}`); },
    removeEventListener(type, listener) { this.listeners = this.listeners.filter((one) => one.type !== type || one.listener !== listener); } });
  const fire = (id, type, event = {}) => nodes[id].listeners.filter((one) => one.type === type).map((one) => one.listener(event));
  let inProgress = false;
  let pending = null;
  let mode = false;
  let autoplaying = false;
  const controls = mountReadControls({
    byId: (id) => target(id),
    win: () => target("window"),
    stepReadSpeed: (direction) => log.push(`pace ${direction}`),
    commitReadSpeedBox: (...args) => log.push(`pace box ${args.length}`),
    stepReading: (delta) => { log.push(`block ${delta}`); return "stepped"; },
    stepSection: (delta) => log.push(`section ${delta}`),
    onReadGripDown: (event) => { log.push(`grip down ${event.n}`); return "grip"; },
    onReadGripMove: (event) => log.push(`grip move ${event.n}`),
    onReadGripUp: (...args) => log.push(`grip up ${args.length}`),
    onReadGripKey: (event) => log.push(`grip key ${event.key}`),
    moveReadSteer: (offset) => log.push(`home ${offset}`),
    onReadResizeDown: (event) => log.push(`resize down ${event.n}`),
    onReadResizeMove: (event) => log.push(`resize move ${event.n}`),
    onReadResizeUp: (...args) => log.push(`resize up ${args.length}`),
    onReadResizeKey: (event) => log.push(`resize key ${event.key}`),
    setReadSteerWidth: (px) => log.push(`width ${px}`),
    placeReadSteer: (...args) => log.push(`place ${args.length}`),
    cycleAutoplay: () => { autoplaying = !autoplaying; log.push(`autoplay ${autoplaying}`); },
    goOtherWay: () => log.push("turn"),
    dismissAutoplayTurn: () => log.push("turn dismissed"),
    forgetAutoplayHalt: () => log.push("halt forgotten"),
    readInProgress: () => inProgress,
    toggleReadingPaused: () => log.push("pause"),
    doc: () => target("document"),
    pauseForComposer: () => log.push("composer pause"),
    pendingRead: () => pending,
    readingMode: () => mode,
    setReadingMode: (on) => { mode = on; log.push(`mode ${on}`); },
    leaveReadingMode: (...args) => log.push(`leave ${args.length}`),
  });
  assert.deepStrictEqual(log, ["listen read-speed-down click", "listen read-speed-up click", "listen read-speed-box change",
    "listen read-speed-box blur", "listen read-speed-box keydown", "listen read-prev click", "listen read-next click",
    "listen read-section-prev click", "listen read-section-next click", "listen read-steer-grip pointerdown",
    "listen read-steer-grip pointermove", "listen read-steer-grip pointerup", "listen read-steer-grip pointercancel",
    "listen read-steer-grip lostpointercapture", "listen read-steer-grip keydown", "listen read-steer-grip dblclick",
    "listen read-steer-resize pointerdown", "listen read-steer-resize pointermove", "listen read-steer-resize pointerup",
    "listen read-steer-resize pointercancel", "listen read-steer-resize lostpointercapture", "listen read-steer-resize keydown",
    "listen read-steer-resize dblclick",
    "listen read-autoplay click", "listen autoplay-turn-go click", "listen autoplay-turn-dismiss click", "listen window resize", "listen read-aloud click", "listen read-aloud-stop click",
    "listen read-aloud-stop click", "listen document pointerdown", "listen document focusin"], "a listener was added out of the page's order");
  // `#1967 vibe-talk-reader-pause-on-any-composer`: focus in a reply composer holds the read; any other focus does not.
  fire("document", "focusin", { target: { id: "reply-text" } });
  fire("document", "focusin", { target: { id: "quick-reply-text" } });
  fire("document", "focusin", { target: { id: "compose-text" } });
  fire("document", "focusin", { target: { id: "read-aloud" } });
  fire("document", "focusin", { target: null });
  fire("document", "focusin", {});
  assert.equal(log.filter((one) => one === "composer pause").length, 2, "a non-reply focus held the read, or a reply focus did not");
  log.length = 0;
  fire("read-speed-down", "click");
  fire("read-speed-up", "click");
  fire("read-speed-box", "change", { n: 1 });
  fire("read-speed-box", "blur", { n: 1 });
  let refused = 0;
  const key = (name) => ({ key: name, preventDefault: () => { refused += 1; } });
  for (const name of ["Enter", "ArrowUp", "ArrowDown", "a"]) fire("read-speed-box", "keydown", key(name));
  assert.equal(refused, 3, "the pace box kept a key's default it takes, or took one it does not");
  assert.deepStrictEqual(fire("read-prev", "click"), [undefined], "a step answered what it did, which the page's never has");
  fire("read-next", "click");
  fire("read-section-prev", "click");
  fire("read-section-next", "click");
  assert.deepStrictEqual(fire("read-steer-grip", "pointerdown", { n: 1 }), ["grip"]);
  fire("read-steer-grip", "pointermove", { n: 2 });
  for (const type of ["pointerup", "pointercancel", "lostpointercapture"]) fire("read-steer-grip", type, { n: 3 });
  fire("read-steer-grip", "keydown", { key: "Home" });
  fire("read-steer-grip", "dblclick");
  fire("read-steer-resize", "pointerdown", { n: 1 });
  fire("read-steer-resize", "pointermove", { n: 2 });
  for (const type of ["pointerup", "pointercancel", "lostpointercapture"]) fire("read-steer-resize", type, { n: 3 });
  fire("read-steer-resize", "keydown", { key: "ArrowRight" });
  fire("read-steer-resize", "dblclick");
  fire("read-autoplay", "click");
  fire("autoplay-turn-go", "click");
  fire("autoplay-turn-dismiss", "click");
  fire("window", "resize", { n: 4 });
  assert.deepStrictEqual(log, ["pace -1", "pace 1", "pace box 0", "pace box 0", "pace box 0", "pace 1", "pace -1", "block -1", "block 1",
    "section -1", "section 1", "grip down 1", "grip move 2", "grip up 0", "grip up 0", "grip up 0", "grip key Home", "home null",
    "resize down 1", "resize move 2", "resize up 0", "resize up 0", "resize up 0", "resize key ArrowRight", "width null",
    "autoplay true", "turn", "turn dismissed", "place 0"]);
  log.length = 0;
  // Read: the mode with nothing playing; Stop while a read is fetched; Pause or Resume while one plays or is held.
  fire("read-aloud", "click");
  pending = "7";
  fire("read-aloud", "click");
  inProgress = true;
  fire("read-aloud", "click");
  fire("read-aloud-stop", "click", { n: 5 });
  assert.deepStrictEqual(log, ["mode true", "leave 0", "pause", "leave 0", "halt forgotten"]);
  controls.unmount();
  assert.ok(Object.values(nodes).every((one) => one.listeners.length === 0), "a listener outlived unmount");
});

test("`#624 voice-page-modularity`: the call's controls reach the act each names in the page's order, answer what it answers, and come down again", () => {
  const { mountCallControls } = VIEW_VOICE;
  const log = [];
  const nodes = {};
  const target = (id) => (nodes[id] ||= { id, listeners: [],
    addEventListener(type, listener) { this.listeners.push({ type, listener }); log.push(`listen ${id} ${type}`); },
    removeEventListener(type, listener) { this.listeners = this.listeners.filter((one) => one.type !== type || one.listener !== listener); } });
  const fire = (id, type, event = {}) => nodes[id].listeners.filter((one) => one.type === type).map((one) => one.listener(event));
  const controls = mountCallControls({
    byId: (id) => target(id),
    onTalk: (...args) => { log.push(`talk ${args.length}`); return "talked"; },
    hangUp: (...args) => { log.push(`hang up ${args.length}`); return "hung up"; },
    haltAutoplay: (...args) => log.push(`halt ${args.length}`),
    clearView: (...args) => { log.push(`clear ${args.length}`); return "cleared"; },
    forgetConversations: (...args) => { log.push(`forget ${args.length}`); return "forgotten"; },
    toggleSpeaker: (...args) => { log.push(`speaker ${args.length}`); return "speaker"; },
    retryStart: (...args) => { log.push(`retry ${args.length}`); return "retried"; },
  });
  assert.deepStrictEqual(log, ["listen talk click", "listen hang-up click", "listen hang-up click", "listen clear-view click",
    "listen forget-conversations click", "listen speaker click", "listen retry-start click"], "a listener was added out of the page's order");
  log.length = 0;
  assert.deepStrictEqual(fire("talk", "click", { n: 1 }), ["talked"], "Talk did not answer what the call's own Talk answers");
  // Hang up ends the call, and then the going on of a read (`#886 voice-page-autoplay`).
  // (The halt answers the log's length, as the stand-in's push does.)
  assert.deepStrictEqual(fire("hang-up", "click", { n: 2 }), ["hung up", 3]);
  assert.deepStrictEqual(fire("clear-view", "click", { n: 3 }), ["cleared"]);
  assert.deepStrictEqual(fire("forget-conversations", "click", { n: 4 }), ["forgotten"]);
  assert.deepStrictEqual(fire("speaker", "click", { n: 5 }), ["speaker"]);
  assert.deepStrictEqual(fire("retry-start", "click", { n: 6 }), ["retried"]);
  assert.deepStrictEqual(log, ["talk 0", "hang up 0", "halt 0", "clear 0", "forget 0", "speaker 0", "retry 0"], "an act was handed the event, which none of the page's takes");
  controls.unmount();
  assert.ok(Object.values(nodes).every((one) => one.listeners.length === 0), "a listener outlived unmount");
});

test("`#624 voice-page-modularity`: the page's buttons beside the call reach the act each names in the page's order, the press handed to the acts that take it, and come down again", () => {
  const { mountPageButtons } = VIEW_VOICE;
  const log = [];
  const nodes = {};
  const target = (id) => (nodes[id] ||= { id, value: "", listeners: [],
    addEventListener(type, listener) { this.listeners.push({ type, listener }); log.push(`listen ${id} ${type}`); },
    removeEventListener(type, listener) { this.listeners = this.listeners.filter((one) => one.type !== type || one.listener !== listener); } });
  const fire = (id, type, event = { id }) => nodes[id].listeners.filter((one) => one.type === type).map((one) => one.listener(event));
  const act = (name) => (...args) => { log.push(`${name}${args.map((one) => ` ${one && one.id ? `event:${one.id}` : one}`).join("")}`); return name; };
  const buttons = mountPageButtons({
    lookup: (id) => target(id),
    dismissBanner: act("dismiss banner"), dismissStatus: act("dismiss status"), sendPostProposal: act("send post"),
    cancelPostProposal: act("cancel post"), togglePostDraft: act("more"), openSettings: act("open settings"), clearError: act("clear error"),
    readOnDevice: act("read on device"), toggleAudioSource: act("toggle source"), setWitVoice: act("voice"), setReadAudioSource: act("source"),
    closeSettings: act("close settings"),
  });
  assert.deepStrictEqual(log, ["listen dismiss-banner click", "listen dismiss-status click", "listen post-confirm-send click",
    "listen post-confirm-cancel click", "listen post-confirm-more click", "listen open-settings click", "listen dismiss-error click",
    "listen read-on-device click", "listen audio-source click", "listen settings-wit-voice change", "listen settings-audio-source change",
    "listen close-settings click"], "a button was heard out of the page's order");
  log.length = 0;
  for (const id of ["dismiss-banner", "dismiss-status", "post-confirm-send", "post-confirm-cancel", "post-confirm-more", "open-settings",
    "dismiss-error", "read-on-device", "audio-source", "close-settings"]) fire(id, "click");
  nodes["settings-wit-voice"].value = "aria";
  fire("settings-wit-voice", "change");
  nodes["settings-audio-source"].value = "device";
  assert.deepStrictEqual(fire("settings-audio-source", "change"), ["source"], "what an act answers did not reach the dispatcher");
  assert.deepStrictEqual(log, ["dismiss banner event:dismiss-banner", "dismiss status event:dismiss-status", "send post event:post-confirm-send",
    "cancel post event:post-confirm-cancel", "more", "open settings", "clear error event:dismiss-error", "read on device event:read-on-device",
    "toggle source", "close settings event:close-settings", "voice aria", "source device"]);
  buttons.unmount();
  assert.ok(Object.values(nodes).every((one) => one.listeners.length === 0), "a listener outlived unmount");
});

test("`#624 voice-page-modularity`: the call's box and the canned prompts are restored as kept and heard in the page's order, each prompt's button sending its own, and come down again", () => {
  const { mountCallComposer } = VIEW_VOICE;
  const log = [];
  const nodes = {};
  const target = (id) => (nodes[id] ||= { id, value: "", listeners: [],
    addEventListener(type, listener) { this.listeners.push({ type, listener }); log.push(`listen ${id} ${type}`); },
    removeEventListener(type, listener) { this.listeners = this.listeners.filter((one) => one.type !== type || one.listener !== listener); } });
  const fire = (id, type) => nodes[id].listeners.filter((one) => one.type === type).map((one) => one.listener({ type }));
  const entries = [{ field: "prompt-a", button: "send-a", key: "a" }, { field: "prompt-b", button: "send-b", key: "b" }];
  const composer = mountCallComposer({
    lookup: (id) => target(id),
    sendTyped: (...args) => { log.push(`send ${args.length}`); return "sending"; },
    storedComposeDraft: () => { log.push("stored draft"); return "half a thought"; },
    composerFocused: () => log.push("focused"),
    composeInput: () => log.push("input"),
    cannedPrompts: entries,
    storedCannedPrompts: () => { log.push("stored prompts"); return { a: "what's new?", b: "summarise" }; },
    cannedPromptsChanged: (...args) => log.push(`prompts changed ${args.length}`),
    pressCannedPrompt: (entry) => log.push(`press ${entry.key}`),
  });
  assert.deepStrictEqual(log, ["listen send-text click", "stored draft", "listen compose-text focus", "listen compose-text input",
    "stored prompts", "listen prompt-a input", "listen prompt-a change", "listen send-a click",
    "stored prompts", "listen prompt-b input", "listen prompt-b change", "listen send-b click"], "restored or heard out of the page's order");
  assert.deepStrictEqual([nodes["compose-text"].value, nodes["prompt-a"].value, nodes["prompt-b"].value], ["half a thought", "what's new?", "summarise"]);
  log.length = 0;
  assert.deepStrictEqual(fire("send-text", "click"), ["sending"], "Send did not answer what the send answers");
  fire("compose-text", "focus");
  fire("compose-text", "input");
  fire("prompt-b", "input");
  fire("prompt-a", "change");
  fire("send-b", "click");
  fire("send-a", "click");
  assert.deepStrictEqual(log, ["send 0", "focused", "input", "prompts changed 0", "prompts changed 0", "press b", "press a"]);
  composer.unmount();
  assert.ok(Object.values(nodes).every((one) => one.listeners.length === 0), "a listener outlived unmount");
});

test("`#1251 scroll-single-owner`: the transcript follows while its footing note stands, until the reader scrolls away", () => {
  const { createVoiceTranscript } = VIEW_VOICE;
  const follows = [];
  let atFoot = true;
  const label = { className: "seam-label", textContent: "", childNodes: [], children: [] };
  const chip = { className: "seam-recap", textContent: "", childNodes: [], children: [] };
  const summary = { className: "seam-summary", childNodes: [label, chip], children: [label, chip], setAttribute: () => {}, insertBefore: () => {} };
  const detail = { className: "seam-detail", textContent: "", childNodes: [], children: [], parentNode: null };
  const recapDetail = { className: "seam-recap-detail", textContent: "", childNodes: [], children: [], parentNode: null };
  const details = { className: "", childNodes: [summary, detail, recapDetail], children: [summary, detail, recapDetail] };
  detail.parentNode = details;
  recapDetail.parentNode = details;
  const seamRow = {
    className: "seam", childNodes: [details], children: [details],
    getAttribute: (name) => (name === "data-ends" ? "c1" : name === "data-cause" ? "hangup" : null),
    getBoundingClientRect: () => ({ height: 20 }),
  };
  const list = { children: [seamRow] };
  const area = { scrollHeight: 1000, scrollTop: 300, clientHeight: 660 };
  const generic = { hidden: true, textContent: "", childNodes: [], children: [], setAttribute: () => {}, getAttribute: () => null, style: { setProperty: () => {} } };
  const deps = new Proxy({}, {
    get(_target, key) {
      if (key === "session") return {};
      if (key === "leftEl") return (id) => (id === "scroll-area" ? area : list);
      if (key === "el") return () => generic;
      if (key === "atBottom") return () => atFoot;
      if (key === "followIfPinned") return (pinned) => follows.push(pinned);
      return () => undefined;
    },
  });
  const transcript = createVoiceTranscript(deps);
  const recap = { state: "sent", words: 11, lines: 2, dropped: 0, transport: "replay_frame" };
  transcript.noteCallRecap(recap);
  assert.deepStrictEqual(follows, [true], "a reader at the foot was not followed, noting the footing");
  // A growth the instantaneous measure would lose (the reader now stands past the slack,
  // never having scrolled): the note still follows.
  atFoot = false;
  transcript.noteCallRecap(recap);
  assert.deepStrictEqual(follows, [true, true], "an unfollowed growth cleared the transcript's footing");
  // The reader scrolls away: the note is cleared and later growths are not followed.
  area.scrollTop = 100;
  transcript.noteCallRecap(recap);
  assert.deepStrictEqual(follows, [true, true, false], "a reader who scrolled away was still followed");
});
