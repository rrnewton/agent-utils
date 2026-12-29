// The open-in-view choice, the page's quiet guards, Settings' way out, and the message pop-outs
// (`#2863`): their owners, over fakes (`#624 voice-page-modularity`).

import assert from "node:assert/strict";
import { test } from "node:test";
import { createPageGuards } from "../../../web/src/app/guards.ts";
import { createOpenInView } from "../../../web/src/view/channel/openinview.ts";
import { POPOUT_FEATURES, POPOUT_STALE_WORDS, createMessagePopouts, popoutName } from "../../../web/src/view/channel/popout.ts";
import { createScreenShowing } from "../../../web/src/view/shell/screenshowing.ts";

test("the open-in-view choice is kept and drawn, and links redraw per column", () => {
  const record = [];
  const owner = createOpenInView({
    threading: () => true,
    eachColumn: (act) => { record.push("column"); act(); },
    el: (id) => ({ replaceChildren: (...nodes) => record.push(`${id}<=${nodes.length}`) }),
    renderCachedTimeline: () => record.push("timeline"),
    view: () => "threads",
    threadCards: (threads) => { record.push(`cards=${threads}`); return ["card"]; },
    threads: () => "held",
    renderSideColumn: () => record.push("side"),
    regroupChannelRows: () => record.push("regroup"),
    storedChoice: () => "main",
    keepChoice: (view) => record.push(`keep=${view}`),
    renderChoice: () => record.push("draw"),
  });
  assert.equal(owner.storedOpenInView(), "main");
  owner.chooseOpenInView("flat");
  owner.redrawMessageLinks();
  assert.deepEqual(record, [
    "keep=flat", "draw",
    "column", "discord-log<=0", "timeline",
    "column", "cards=held", "thread-list<=1",
    "side",
  ]);
});

test("the quiet guards say what failed and tear nothing down", async () => {
  const said = [];
  const { guardQuietly, refreshQuietly } = createPageGuards({
    showError: (text) => said.push(text),
    readableChannelFailure: (error) => `words: ${error.message}`,
  });
  await guardQuietly(async () => { throw new Error("boom"); })();
  await refreshQuietly(async () => { throw { message: "slow", shownInPill: true }; })();
  await refreshQuietly(async () => { throw new Error("down"); })();
  assert.deepEqual(said, ["boom", "words: down"]);
});

test("leaving Settings blurs a held field and goes back where it was opened from", () => {
  const record = [];
  const held = { blur: () => record.push("blur") };
  globalThis.document = { activeElement: held };
  const noop = () => {};
  const elements = new Map();
  const showing = createScreenShowing({
    screens: {
      screen: () => "settings",
      arrive: noop,
      beforeSettings: () => "main",
    },
    el: (id) => {
      if (!elements.has(id)) elements.set(id, { hidden: false, textContent: "", setAttribute: noop });
      return elements.get(id);
    },
    closeOverscroll: noop, holdChannelPlace: noop, postCardBackToMain: noop,
    placePostCard: noop, disarmClear: noop, browserReading: () => false,
    stopReading: noop, closeDismissedSends: noop, renderDismissedSends: noop,
    renderJumpsShown: noop, placeChipsOverComposer: noop, renderControlBar: noop,
    renderColumns: noop, pointSettingsAtReading: noop, refreshUpstreamClear: noop,
    refreshChannelHistory: noop, refreshAgentPrefix: noop, renderIdentities: noop,
    focusLost: () => false, settleFocus: noop, scheduleBackSync: noop,
  });
  showing.closeSettings();
  assert.deepEqual(record, ["blur"]);
  assert.equal(elements.get("screen-main").hidden, false);
  assert.equal(elements.get("screen-settings").hidden, true);
});

// --- `#2863 vibe-talk-message-pop-out` ----------------------------------------------------------
//
// The pop-outs' owner over a fake window: what it draws (stylesheets by address, the root's
// attributes mirrored and kept in step, the header, the whole body of every message in the row,
// imported with no listener), where each tap in the drawing goes, and what stale and blocked do.


/** An element as the pop-out owner uses one, and no more. */
class PopNode {
  constructor(tagName) {
    this.tagName = tagName;
    this.className = "";
    this.textContent = "";
    this.hidden = false;
    this.disabled = false;
    this.children = [];
    this.parentNode = null;
    this.attributes = new Map();
    this.listeners = new Map();
  }
  setAttribute(name, value) { this.attributes.set(name, String(value)); }
  getAttribute(name) { return this.attributes.has(name) ? this.attributes.get(name) : null; }
  hasAttribute(name) { return this.attributes.has(name); }
  removeAttribute(name) { this.attributes.delete(name); }
  append(...kids) { for (const kid of kids) { kid.parentNode = this; this.children.push(kid); } }
  replaceChildren(...kids) { this.children = []; this.append(...kids); }
  addEventListener(type, fn) { this.listeners.set(type, [...(this.listeners.get(type) || []), fn]); }
  dispatch(type, event) { for (const fn of this.listeners.get(type) || []) fn(event); }
  all() { return this.children.flatMap((kid) => [kid, ...kid.all()]); }
}

function popClone(node) {
  const copy = new PopNode(node.tagName);
  Object.assign(copy, { className: node.className, textContent: node.textContent, hidden: node.hidden });
  for (const [key, value] of node.attributes) copy.attributes.set(key, value);
  copy.append(...node.children.map(popClone));
  return copy;
}

function popWindow(name) {
  const documentElement = new PopNode("html");
  const head = new PopNode("head");
  const body = new PopNode("body");
  return {
    name, closed: false, focuses: 0, closes: 0,
    focus() { this.focuses += 1; },
    close() { this.closes += 1; this.closed = true; },
    document: { documentElement, head, body, title: "", createElement: (tag) => new PopNode(tag), importNode: (node) => popClone(node) },
  };
}

/** A body as the page's renderer draws one: a paragraph per message, its links as given. */
function popBody(body, messages) {
  for (const message of messages) {
    const p = new PopNode("p");
    p.textContent = message.content;
    for (const link of message.links || []) {
      const a = new PopNode("a");
      for (const [key, value] of Object.entries(link)) a.setAttribute(key, value);
      a.addEventListener("click", () => { throw new Error("a main-document listener ran in the window"); });
      p.append(a);
    }
    body.append(p);
  }
}

function popoutHarness({ blocked = false, keeps = () => true } = {}) {
  const said = [];
  const windows = [];
  let root = [["data-theme", "dark"], ["style", "--msg-scale: 1.2"]];
  const owner = createMessagePopouts({
    openWindow: (name, features) => {
      said.push(`open ${name} ${features}`);
      if (blocked) return null;
      let win = windows.find((one) => one.name === name && !one.closed);
      if (!win) { win = popWindow(name); windows.push(win); }
      return win;
    },
    stylesheets: () => ["https://vibe.example/style.css", "https://vibe.example/voice.css"],
    rootAttributes: () => root,
    renderBodyInto: (body, messages) => popBody(body, messages),
    channelLabel: () => "lead team",
    keepsInApp: (ref) => keeps(ref),
    followLink: (ref, kind) => said.push(`follow ${ref.channel}/${ref.message}/${ref.thread} ${kind}`),
    openDocument: (key) => said.push(`doc ${key}`),
    staleLink: () => said.push("stale-link"),
    showPopped: (channel, message) => said.push(`show ${channel}/${message.id}`),
    blocked: () => said.push("blocked"),
    focusMain: () => said.push("focus-main"),
  });
  return { owner, said, windows, setRoot: (next) => { root = next; } };
}

function withPopDocument(act) {
  const before = globalThis.document;
  globalThis.document = { createElement: (tag) => new PopNode(tag) };
  try {
    return act();
  } finally {
    globalThis.document = before;
  }
}

const POP_MESSAGES = [
  { id: "300", author: "ada", author_is_bot: false, timestamp: "2026-08-19T04:31:00.000Z", content: "see these",
    links: [
      { href: "https://chat.example/204", "data-msg": "discord:C1:204:T9", "data-shortref": "email" },
      { href: "https://chat.example/doc", "data-doc": "guide" },
      { href: "https://elsewhere.example/" },
      { href: "https://chat.example/x", "data-msg": "not-a-mark" },
    ] },
  { id: "301", author: "ada", author_is_bot: false, timestamp: "2026-08-19T04:32:00.000Z", content: "and the second half" },
];

test("`#2863`: a popped-out message is drawn whole into a blank window of its own: the page's stylesheets, the root's attributes kept in step, a header, every message of the row, no listener carried", () => withPopDocument(() => {
  const { owner, said, windows, setRoot } = popoutHarness();
  const win = owner.open("C1", POP_MESSAGES);
  assert.equal(win, windows[0]);
  assert.equal(said[0], `open ${popoutName("C1", "300")} ${POPOUT_FEATURES}`);
  assert.equal(popoutName("C1", "300"), "vibe-talk-message-C1-300");
  assert.equal(popoutName("a:b/c", "1 2"), "vibe-talk-message-a_b_c-1_2", "a window name outside the page's alphabet");
  assert.equal(win.focuses, 1, "the window was not brought forward");
  const doc = win.document;
  assert.deepEqual(doc.head.children.map((node) => [node.tagName, node.getAttribute("rel"), node.getAttribute("href")]),
    [["link", "stylesheet", "https://vibe.example/style.css"], ["link", "stylesheet", "https://vibe.example/voice.css"]]);
  assert.equal(doc.documentElement.getAttribute("data-theme"), "dark");
  assert.equal(doc.documentElement.getAttribute("style"), "--msg-scale: 1.2");
  assert.match(doc.title, /^ada · #lead team · /);
  assert.equal(doc.body.className, "popout-body");
  const [root] = doc.body.children;
  assert.deepEqual(root.children.map((node) => node.className), ["popout-stale", "popout-head", "popout-message"]);
  const card = root.children[2];
  assert.equal(card.getAttribute("data-id"), "300");
  assert.deepEqual(card.all().filter((node) => node.tagName === "p").map((node) => node.textContent),
    ["see these", "and the second half"], "not every message of the row was drawn");
  const anchors = card.all().filter((node) => node.tagName === "a");
  assert.ok(anchors.every((a) => a.listeners.size === 0), "a listener of the main document came with the drawing");
  assert.ok(anchors.every((a) => a.getAttribute("target") === "_blank"), "a link here could navigate the window away");
  assert.equal(anchors[2].getAttribute("rel"), "noopener noreferrer");

  // A theme change in the main window is mirrored, and an attribute it drops is dropped here.
  setRoot([["data-theme", "light"]]);
  owner.mirror();
  assert.equal(doc.documentElement.getAttribute("data-theme"), "light");
  assert.equal(doc.documentElement.getAttribute("style"), null, "an attribute the main root dropped stayed");
  assert.deepEqual(owner.openNames(), ["vibe-talk-message-C1-300"]);
  // Closed by the reader: forgotten.
  win.closed = true;
  assert.deepEqual(owner.openNames(), []);
}));

test("`#2863`: each tap in a pop-out goes where it belongs: a message link to the main window's jump with its short-reference kind, a document link to the reader, an unreadable mark to the stale-link reason, the rest to the browser; stale makes the links inert in the markup", () => withPopDocument(() => {
  const { owner, said, windows } = popoutHarness({ keeps: (ref) => ref.channel === "C1" });
  owner.open("C1", POP_MESSAGES);
  const [root] = windows[0].document.body.children;
  const card = root.children[2];
  const [message, doc, outside, unreadable] = card.all().filter((node) => node.tagName === "a");
  const tap = (target, extra = {}) => {
    const event = { target, button: 0, prevented: false, preventDefault() { this.prevented = true; }, ...extra };
    root.dispatch("click", event);
    return event;
  };
  said.length = 0;
  assert.equal(tap(message).prevented, true);
  assert.deepEqual(said, ["follow C1/204/T9 email", "focus-main"]);
  said.length = 0;
  assert.equal(tap(doc).prevented, true);
  assert.deepEqual(said, ["doc guide", "focus-main"]);
  said.length = 0;
  assert.equal(tap(outside).prevented, false, "an outside link was taken from the browser");
  assert.equal(tap(message, { metaKey: true }).prevented, false, "a Cmd-tap was taken from the browser");
  assert.equal(tap(message, { button: 1 }).prevented, false, "a middle-button tap was taken from the browser");
  assert.deepEqual(said, []);
  assert.equal(tap(unreadable).prevented, true);
  assert.deepEqual(said, ["stale-link", "focus-main"]);
  said.length = 0;
  const show = root.children[1].children.find((node) => node.className === "popout-show");
  show.dispatch("click");
  assert.deepEqual(said, ["show C1/300", "focus-main"]);

  // Stale: banner up, in-app links lose their addresses, buttons disabled; taps go nowhere.
  said.length = 0;
  owner.staleAll();
  assert.equal(root.hasAttribute("data-stale"), true);
  assert.equal(root.children[0].hidden, false);
  assert.equal(root.children[0].textContent, POPOUT_STALE_WORDS);
  assert.equal(message.getAttribute("href"), null);
  assert.equal(message.getAttribute("data-href"), "https://chat.example/204");
  assert.equal(doc.getAttribute("href"), null);
  assert.equal(outside.getAttribute("href"), "https://elsewhere.example/", "an outside link lost its address");
  assert.equal(show.disabled, true);
  assert.equal(tap(message).prevented, true);
  show.dispatch("click");
  assert.deepEqual(said, [], "a stale window still drove the main window");

  // Drawn again (reopened): fresh, live, and the old drawing's listener gone with it.
  owner.open("C1", POP_MESSAGES);
  const [fresh] = windows[0].document.body.children;
  assert.notEqual(fresh, root);
  assert.equal(fresh.children[0].hidden, true, "the redrawn window is stale");
  assert.equal(windows.length, 1, "reopening stacked a second window");
}));

test("`#2863`: a link to a channel this app does not read is the browser's; a blocked window says so and draws nothing", () => withPopDocument(() => {
  const { owner, said, windows } = popoutHarness({ keeps: () => false });
  owner.open("C1", POP_MESSAGES);
  const [root] = windows[0].document.body.children;
  const [message] = root.children[2].all().filter((node) => node.tagName === "a");
  said.length = 0;
  const event = { target: message, button: 0, prevented: false, preventDefault() { this.prevented = true; } };
  root.dispatch("click", event);
  assert.equal(event.prevented, false);
  assert.deepEqual(said, []);
  const blocked = popoutHarness({ blocked: true });
  assert.equal(blocked.owner.open("C1", POP_MESSAGES), null);
  assert.deepEqual(blocked.said.slice(1), ["blocked"]);
  assert.deepEqual(blocked.owner.openNames(), []);
}));

test("`#3469` review: a forgotten credential's pop-outs are blanked and closed, not bannered, and a window the browser keeps is still empty", () => withPopDocument(() => {
  const { owner, said, windows } = popoutHarness();
  owner.open("C1", POP_MESSAGES);
  owner.open("C2", [{ ...POP_MESSAGES[0], id: "400", author: "bo", content: "other words", links: [] }]);
  const [first, second] = windows;
  const [root] = first.document.body.children;
  const [message] = root.children[2].all().filter((node) => node.tagName === "a");
  // The browser won't close the second one: that may not stop the first,
  // and the kept window may not stand as it was either.
  second.close = () => { throw new Error("kept"); };
  said.length = 0;
  owner.forget();
  for (const win of windows) {
    assert.equal(win.document.title, "", "the title still names the author and channel");
    assert.deepEqual(win.document.body.children, [], "the message still stands in the window");
    assert.deepEqual(win.document.head.children, []);
    assert.equal(win.document.body.className, "");
  }
  assert.deepEqual([first.closes, first.closed], [1, true], "the window wasn't closed");
  assert.deepEqual(owner.openNames(), [], "the map kept a forgotten window");
  // A tap already on its way drives nothing, and mirroring finds nothing.
  const event = { target: message, button: 0, prevented: false, preventDefault() { this.prevented = true; } };
  root.dispatch("click", event);
  owner.mirror();
  owner.staleAll();
  assert.deepEqual(said, [], "a forgotten window still drove the main window");
  // The same message pops out afresh under the next credential.
  const again = owner.open("C1", POP_MESSAGES);
  assert.equal(again.document.body.children.length, 1);
  assert.match(again.document.title, /^ada ·/);
}));
