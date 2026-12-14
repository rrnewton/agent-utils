// Tests for web/src/view/composer/ on its own: the module built as the page build builds it and
// held directly, with no page around it (`#624 voice-page-modularity`). The page's behaviour over
// the same module is tested in ../voice_page.test.mjs.

import { test } from "node:test";
import assert from "node:assert/strict";

import { moduleForTests } from "../../../web/build.mjs";

/** The message boxes' keys and growth (web/src/view/composer). */
const VIEW_COMPOSER = await moduleForTests("src/view/composer/index.ts");

test("`#624 voice-page-modularity`: what a key does in a message box, and a paste's own new line, from the module alone", () => {
  const { createComposerKeys, PASTE_ENTER_MS } = VIEW_COMPOSER;
  let now = 1000;
  let enter = true;
  const keys = createComposerKeys({ now: () => now, enterSends: () => enter });
  const box = {};
  let prevented = 0;
  const key = (over = {}) => ({ key: "Enter", preventDefault: () => { prevented += 1; }, ...over });
  const send = () => "sent";
  assert.equal(keys.onKey(key(), send, box), "sent");
  assert.equal(keys.onKey(key({ shiftKey: true }), send, box), undefined, "Shift+Enter sent");
  assert.equal(keys.onKey(key({ isComposing: true }), send, box), undefined, "an Enter accepting a composed word sent");
  assert.equal(keys.onKey(key({ keyCode: 229 }), send, box), undefined);
  assert.equal(keys.onKey(key({ repeat: true }), send, box), undefined, "a held key's repeat sent again");
  assert.equal(keys.onKey(key({ key: "a" }), send, box), undefined);
  enter = false;
  assert.equal(keys.onKey(key(), send, box), undefined, "a bare Enter sent with Enter to send off");
  assert.equal(keys.onKey(key({ metaKey: true }), send, box), "sent", "the chord did not send with the setting off");
  // An Enter within PASTE_ENTER_MS of a paste or a run of text in the same box is that paste's new line.
  enter = true;
  keys.noteInsertion(box, { type: "paste" });
  assert.equal(keys.onKey(key(), send, box), undefined, "a paste's own new line sent it");
  assert.equal(keys.onKey(key(), send, {}), "sent", "a paste in one box held another's Enter");
  now += PASTE_ENTER_MS + 1;
  assert.equal(keys.onKey(key(), send, box), "sent");
  keys.noteInsertion(box, { inputType: "insertText", data: "x" });
  assert.equal(keys.insertedJustNow(box), false, "one typed character counted as a paste");
  keys.noteInsertion(box, { inputType: "insertText", data: "two words" });
  assert.equal(keys.insertedJustNow(box), true);
  keys.noteInsertion(box, { inputType: "insertText", data: "ab", isComposing: true });
  assert.ok(prevented > 0);
});

test("`#2859 vibe-talk-composer-at-autocomplete`: the popup's Enter picks and never sends, and a pick is not a paste", () => {
  const { createComposerKeys } = VIEW_COMPOSER;
  let open = true;
  const picked = [];
  const keys = createComposerKeys({
    now: () => 1000,
    enterSends: () => true,
    mentionKey: (event) => {
      if (!open || event.key !== "Enter") return false;
      picked.push(event.key);
      return true;
    },
  });
  const box = {};
  let sends = 0;
  const send = () => { sends += 1; return "sent"; };
  assert.equal(keys.onKey({ key: "Enter", preventDefault() {} }, send, box), undefined, "the popup's Enter sent");
  assert.deepStrictEqual(picked, ["Enter"]);
  assert.equal(sends, 0);
  open = false;
  assert.equal(keys.onKey({ key: "Enter", preventDefault() {} }, send, box), "sent", "a closed popup held Enter back");
  assert.equal(sends, 1);
  // A pick's insertion noted as a paste-run would eat the next Enter; forgotten, it sends at once.
  keys.noteInsertion(box, { inputType: "insertText", data: "@Ada Lovelace " });
  assert.equal(keys.insertedJustNow(box), true);
  keys.forgetInsertion(box);
  assert.equal(keys.insertedJustNow(box), false);
  assert.equal(keys.onKey({ key: "Enter", preventDefault() {} }, send, box), "sent", "Enter after a pick was eaten as a paste");
  assert.equal(sends, 2);
});

test("`#2859 vibe-talk-composer-at-autocomplete`: the popup opens on a token, picks by key and click, and closes clean", () => {
  const { mountMentionPopup } = VIEW_COMPOSER;
  const wasDocument = globalThis.document;
  const element = (extra = {}) => ({
    style: {}, children: [], attributes: {}, listeners: {},
    setAttribute(name, value) { this.attributes[name] = value; },
    removeAttribute(name) { delete this.attributes[name]; },
    addEventListener(type, fn) { (this.listeners[type] ??= []).push(fn); },
    removeEventListener() {},
    append(...kids) { this.children.push(...kids); },
    replaceChildren(...kids) { this.children = kids; },
    dispatchEvent(event) { for (const fn of this.listeners[event.type] ?? []) fn(event); return true; },
    getBoundingClientRect: () => ({ top: 400, bottom: 448, left: 16, right: 316, width: 300, height: 48 }),
    scrollIntoView() {},
    focus() {},
    ...extra,
  });
  const box = element({ id: "channel-compose-text", value: "", selectionStart: 0,
    setSelectionRange(start, end) { this.selectionStart = start; this.selectionEnd = end; },
    ownerDocument: element({ defaultView: null }) });
  const popup = element({ id: "mention-popup", hidden: true });
  globalThis.document = { createElement: () => element(), activeElement: box, execCommand: undefined };
  try {
    const picks = [];
    let forgotten = 0;
    const people = [
      { id: "U1", name: "Ada Lovelace", bot: false, inThread: false, lastSpokeMs: 200, spokeCount: 2 },
      { id: "U2", name: "Bo", bot: true, inThread: false, lastSpokeMs: 100, spokeCount: 1 },
    ];
    const popupOwner = mountMentionPopup({
      box, popup,
      candidates: () => people,
      addPick: (pick) => picks.push(pick),
      forgetInsertion: () => { forgotten += 1; },
      narrow: () => false,
      visibleViewport: () => ({ top: 0, height: 800, width: 400 }),
    });
    const type = (value, caret) => {
      box.value = value;
      box.selectionStart = caret;
      box.dispatchEvent({ type: "input" });
    };
    type("hi @a", 5);
    assert.equal(popupOwner.open(), true, "the popup did not open on @a");
    assert.equal(popup.children.length, 1, "the popup offered more than the one match");
    assert.equal(box.attributes["aria-expanded"], "true");
    assert.equal(popupOwner.handleKey({ key: "Enter", preventDefault() {} }), true);
    assert.deepStrictEqual(picks, [{ id: "U1", name: "Ada Lovelace" }]);
    assert.equal(box.value, "hi @Ada Lovelace ", "the pick did not write @Name and a space");
    assert.equal(box.selectionStart, 17, "the caret did not land after the pick");
    assert.equal(forgotten, 1);
    assert.equal(popupOwner.open(), false, "the popup stayed open after a pick");
    // Arrows wrap, Tab picks, and the bot row says so.
    type("@", 1);
    assert.equal(popup.children.length, 2);
    assert.equal(popup.children[1].attributes["aria-label"], "Bo, bot");
    assert.equal(popupOwner.handleKey({ key: "ArrowDown", preventDefault() {} }), true);
    assert.equal(box.attributes["aria-activedescendant"], "mention-row-1");
    assert.equal(popupOwner.handleKey({ key: "ArrowDown", preventDefault() {} }), true);
    assert.equal(box.attributes["aria-activedescendant"], "mention-row-0", "the choice did not wrap");
    assert.equal(popupOwner.handleKey({ key: "Tab", preventDefault() {} }), true);
    assert.deepStrictEqual(picks[1], { id: "U1", name: "Ada Lovelace" });
    assert.equal(box.value, "@Ada Lovelace ");
    // Escape closes only the popup; an address opens nothing.
    type("mail a@b", 8);
    assert.equal(popupOwner.open(), false, "an address opened the popup");
    type("hi @b", 5);
    assert.equal(popupOwner.open(), true);
    let stopped = 0;
    assert.equal(popupOwner.handleKey({ key: "Escape", preventDefault() {}, stopPropagation: () => { stopped += 1; } }), true);
    assert.equal(stopped, 1, "Escape leaked past the popup");
    assert.equal(popupOwner.open(), false);
    assert.equal(box.value, "hi @b", "Escape changed the words");
    box.dispatchEvent({ type: "keyup" });
    assert.equal(popupOwner.open(), false, "the Escape's own keyup reopened the popup");
    type("hi @bo", 6);
    assert.equal(popupOwner.open(), true, "typing on after Escape did not offer again");
    assert.equal(popupOwner.handleKey({ key: "Escape", preventDefault() {}, stopPropagation() {} }), true);
    assert.equal(popupOwner.handleKey({ key: "Enter", preventDefault() {} }), false, "a closed popup claimed Enter");
    popupOwner.unmount();
  } finally {
    globalThis.document = wasDocument;
  }
});

test("`#624 voice-page-modularity`: the boxes that grow, on stand-in elements, from the module alone", () => {
  const { createComposerGrow, COMPOSER_GROW_BOXES, COMPOSER_GROW_IDS } = VIEW_COMPOSER;
  const made = new Map();
  const element = (id) => {
    if (!made.has(id)) {
      const attributes = new Set();
      made.set(id, { id, checked: false, scrollTop: 0, clientHeight: 400, drawn: true, removed: [],
        setAttribute: (name) => attributes.add(name), removeAttribute: (name) => attributes.delete(name),
        hasAttribute: (name) => attributes.has(name), getClientRects() { return this.drawn ? [{}] : []; },
        getBoundingClientRect: () => (id === "side-composer" ? { top: 500, bottom: 520, height: 20 } : id === "side-scroll" ? { top: 10, bottom: 410, height: 400 } : { top: 0, bottom: 20, height: 20 }),
        style: { removeProperty(name) { made.get(id).removed.push(name); } } });
    }
    return made.get(id);
  };
  const record = { kept: [], followed: [], positioned: [] };
  let focused = null;
  let atFoot = false;
  const grow = createComposerGrow({
    lookup: element, listOf: (field) => element(field.id === "side-compose-text" ? "side-scroll" : "scroll-area"),
    atBottom: () => atFoot, followFoot: (area) => record.followed.push(area.id), nudge: (area, delta) => { area.scrollTop += delta; }, toPosition: (area, top) => { record.positioned.push([area.id, top]); area.scrollTop = top; },
    activeElement: () => focused,
    bottomSlack: 24, fieldSizing: true, keep: (on) => { if (on === "refuse") throw new Error("refused"); record.kept.push(on); },
  });
  assert.equal(grow.on(), false, "the boxes grew before Grow was ticked");
  grow.render(true);
  assert.equal(element("screen-main").hasAttribute("data-composer-grow"), true);
  assert.deepStrictEqual(COMPOSER_GROW_IDS.map((id) => element(id).checked), [true, true, true, true], "a checkbox did not say the one choice");
  assert.deepStrictEqual(COMPOSER_GROW_BOXES.map((id) => element(id).removed), [["height"], ["height"], ["height"], ["height"]],
    "a dragged height was not let go as the boxes began to grow");
  assert.equal(grow.shown(element("channel-compose-text")), true);
  element("channel-compose-grow").drawn = false;
  assert.equal(grow.shown(element("channel-compose-text")), false, "a box grew where its checkbox is not drawn");
  // A list at its foot is put back there as Grow changes; storage refused still honours the choice.
  atFoot = true;
  grow.apply("refuse", element("compose-grow"));
  assert.deepStrictEqual(record.followed, ["scroll-area", "side-scroll"]);
  // Only the box with the focus is kept in view as it grows.
  grow.render(true);
  grow.keepInView(element("side-compose-text"));
  assert.deepStrictEqual(record.positioned, [], "a box without the focus moved its list");
  focused = element("side-compose-text");
  atFoot = false;
  element("side-scroll").scrollTop = 30;
  grow.keepInView(element("side-compose-text"));
  assert.deepStrictEqual(record.positioned, [["side-scroll", 140]], "the focused growing box was not brought whole into its list");
  grow.keepBoxInView(element("channel-composer"), element("scroll-area"));
  assert.deepStrictEqual(record.positioned, [["side-scroll", 140]], "a box already in view moved its list");
  grow.keepBoxInView({ getBoundingClientRect: () => ({ top: 600, bottom: 1100, height: 500 }) }, element("scroll-area"));
  assert.deepStrictEqual(record.positioned.at(-1), ["scroll-area", 600], "a box taller than the list was not put at its top");
});

test("`#624 voice-page-modularity`: a focused field with the visual viewport a keyboard short is a keyboard, and the stylesheet is told", () => {
  const { createOnScreenKeyboard, KEYBOARD_SETTLE_MS } = VIEW_COMPOSER;
  const attrs = new Map();
  const props = new Map();
  const root = {
    clientWidth: 400, clientHeight: 800,
    setAttribute: (name, value) => attrs.set(name, value), getAttribute: (name) => attrs.get(name) ?? null,
    style: { setProperty: (name, value) => props.set(name, value) },
  };
  const field = { tagName: "TEXTAREA", id: "channel-compose-text", type: "textarea", isContentEditable: false, getClientRects: () => [] };
  const els = {
    "read-speed-box": { id: "read-speed-box" }, "speed-popover": { hidden: true }, "keyboard-debug": { checked: false },
    "keyboard-debug-readout": { hidden: true, style: {} },
  };
  let focus = null;
  let viewport = { height: 800, scale: 1, offsetTop: 0 };
  const timers = [];
  const keyboard = createOnScreenKeyboard({
    clock: { setTimeout: (run, ms) => { timers.push({ run, ms }); return timers.length; }, clearTimeout: (h) => { timers[h - 1] = null; } },
    lookup: (id) => els[id] || { id, getClientRects: () => [] },
    el: (id) => els[id],
    viewport: () => viewport, innerHeight: () => 800, scrollY: () => 0, root: () => root,
    activeElement: () => focus, virtualKeyboard: () => undefined, computedStyle: () => null, closeSpeedPopover: () => {}, nudge: (area, delta) => { area.scrollTop += delta; }, toFoot: (area) => { area.scrollTop = area.scrollHeight; },
  });
  keyboard.noteKeyboard();
  assert.equal(attrs.get("data-keyboard"), undefined, "nothing focused, nothing up");
  focus = field;
  viewport = { height: 450, scale: 1, offsetTop: 0 };
  keyboard.noteKeyboard();
  assert.equal(attrs.get("data-keyboard"), "open", "a field in focus and the viewport 350px short");
  assert.equal(timers.at(-1).ms, KEYBOARD_SETTLE_MS, "the jump's moment lasts the settle time");
  viewport = { height: 760, scale: 1, offsetTop: 0 };
  keyboard.noteKeyboard();
  assert.equal(attrs.get("data-keyboard"), "closed", "a toolbar's worth is no keyboard");
  keyboard.showKeyboardDebug(true);
  assert.equal(els["keyboard-debug"].checked, true);
  assert.equal(els["keyboard-debug-readout"].hidden, false);
  assert.match(els["keyboard-debug-readout"].textContent, /^keyboard closed {2}box channel-compose-text \(focus\)/);
  keyboard.showKeyboardDebug(false);
  assert.equal(els["keyboard-debug-readout"].hidden, true);
});

test("`#1144 scrollback-typing-jump`: typed at the foot, the jump is made whole after the caret's reveal, and the room is the fitted list's", () => {
  const { createOnScreenKeyboard } = VIEW_COMPOSER;
  const root = { clientWidth: 412, clientHeight: 915, setAttribute: () => {}, getAttribute: () => null, style: { setProperty: () => {} } };
  const area = { id: "scroll-area", scrollTop: 100, getBoundingClientRect: () => ({ top: 0, bottom: 900 }) };
  // `#2277`: the foot is the whole composer's, its Send row (52px below the box, inside the composer)
  // included: the owner keeps Send in sight, and the keeper that holds the composer keeps the same foot.
  const composer = { id: "channel-composer", parentNode: area,
    getBoundingClientRect: () => ({ top: 793, bottom: 931 + (100 - area.scrollTop) }) };
  const field = { tagName: "TEXTAREA", id: "channel-compose-text", type: "textarea", isContentEditable: false,
    getClientRects: () => [{}], getBoundingClientRect: () => ({ top: 793, bottom: 879 + (100 - area.scrollTop) }) };
  const els = {
    "read-speed-box": { id: "read-speed-box" }, "speed-popover": { hidden: true }, "keyboard-debug": { checked: false },
    "keyboard-debug-readout": { hidden: true, style: {} },
    "channel-composer": composer, "scroll-area": area, "side-scroll": { id: "side-scroll" },
    "channel-send": { id: "channel-send", getClientRects: () => [] },
    "channel-compose-state": { id: "channel-compose-state", getClientRects: () => [] },
    "channel-compose-text": field,
  };
  let footHeld = true;
  const footTakes = [];
  const timers = [];
  const keyboard = createOnScreenKeyboard({
    clock: { setTimeout: (run, ms) => { timers.push({ run, ms }); return timers.length; }, clearTimeout: (h) => { timers[h - 1] = null; } },
    lookup: (id) => els[id] || { id, getClientRects: () => [] },
    el: (id) => els[id],
    viewport: () => ({ height: 579, scale: 1, offsetTop: 300 }), innerHeight: () => 915, scrollY: () => 0, root: () => root,
    activeElement: () => field, virtualKeyboard: () => undefined,
    computedStyle: (node) => (node === composer ? { paddingBottom: "0px", getPropertyValue: (name) => (name === "--keyboard-fit" ? "on" : "") } : null),
    closeSpeedPopover: () => {}, nudge: (area, delta) => { area.scrollTop += delta; }, toFoot: (one) => { footTakes.push(one.id); one.scrollTop = one.scrollHeight; },
  });
  keyboard.noteKeyboard();
  assert.equal(area.scrollTop, 152, "the fit as the keyboard came up left the composer's foot, Send row included, off the keys");
  assert.equal(keyboard.fittedFoot(composer), 879, "the keepers' one foot is the composer's, on the keyboard's top");
  assert.equal(keyboard.fittedFoot(els["side-scroll"]), null, "another element has no fitted foot");
  assert.equal(keyboard.roomIn(area), 21,
    "the room past the rows' foot is the keyboard's inset, so rest on the composer reads pinned (#1144)");
  assert.equal(keyboard.roomIn(els["side-scroll"]), 0, "no room is the keyboard's in another list");
  // The browser reveals the caret alone (the list left with the box part-shown), then the key is noted.
  area.scrollTop = 142;
  keyboard.noteComposerInput(field);
  const due = timers.filter((one) => one && one.ms === 0);
  assert.equal(due.length, 1, "one completion is due for the key");
  due[0].run();
  assert.equal(area.scrollTop, 152, "the whole foot is back on the keyboard's top");
  keyboard.noteComposerInput({ id: "side-compose-text" });
  assert.equal(timers.filter((one) => one && one.ms === 0).length, 1, "another box's key completes nothing here");
});

test("`#1251 scroll-single-owner`: the keyboard going down takes a reader at the foot back to it, through the owner", () => {
  const { createOnScreenKeyboard } = VIEW_COMPOSER;
  const root = { clientWidth: 412, clientHeight: 915, setAttribute: () => {}, getAttribute: () => null, style: { setProperty: () => {} } };
  const area = { id: "scroll-area", scrollTop: 40, scrollHeight: 500, getBoundingClientRect: () => ({ top: 0, bottom: 900 }) };
  const composer = { id: "channel-composer", parentNode: area,
    getBoundingClientRect: () => ({ top: 793, bottom: 931 + (100 - area.scrollTop) }) };
  const field = { tagName: "TEXTAREA", id: "channel-compose-text", type: "textarea", isContentEditable: false,
    getClientRects: () => [{}], getBoundingClientRect: () => ({ top: 793, bottom: 879 + (100 - area.scrollTop) }) };
  const els = {
    "read-speed-box": { id: "read-speed-box" }, "speed-popover": { hidden: true }, "keyboard-debug": { checked: false },
    "keyboard-debug-readout": { hidden: true, style: {} },
    "channel-composer": composer, "scroll-area": area, "side-scroll": { id: "side-scroll" },
    "channel-send": { id: "channel-send", getClientRects: () => [] },
    "channel-compose-state": { id: "channel-compose-state", getClientRects: () => [] },
    "channel-compose-text": field,
  };
  let view = { height: 579, scale: 1, offsetTop: 300 };
  let focus = field;
  const footTakes = [];
  const keyboard = createOnScreenKeyboard({
    clock: { setTimeout: () => 0, clearTimeout: () => {} },
    lookup: (id) => els[id] || { id, getClientRects: () => [] },
    el: (id) => els[id],
    viewport: () => view, innerHeight: () => 915, scrollY: () => 0, root: () => root,
    activeElement: () => focus, virtualKeyboard: () => undefined,
    computedStyle: (node) => (node === composer ? { getPropertyValue: (name) => (name === "--keyboard-fit" ? "on" : "") } : null),
    closeSpeedPopover: () => {}, nudge: (one, delta) => { one.scrollTop += delta; },
    toFoot: (one) => { footTakes.push(one.id); one.scrollTop = one.scrollHeight; },
  });
  keyboard.noteKeyboard();
  view = { height: 915, scale: 1, offsetTop: 0 };
  keyboard.noteKeyboard();
  assert.deepStrictEqual(footTakes, ["scroll-area"], "the keyboard going down did not take the reader back to the foot");
  assert.equal(area.scrollTop, 500, "the reader was not put at the foot the list regained");
  // A reader who had scrolled away from the foot is left where they are.
  footTakes.length = 0;
  area.scrollTop = 40;
  view = { height: 579, scale: 1, offsetTop: 300 };
  keyboard.noteKeyboard();
  keyboard.noteKeyboardReader();
  view = { height: 915, scale: 1, offsetTop: 0 };
  keyboard.noteKeyboard();
  assert.deepStrictEqual(footTakes, [], "the keyboard going down moved a reader who had scrolled away");
});

test("`#821 voice-page-read-aloud-react`: dictation writes unsure then settled words after what the box held, says it listens, and falls back to the keyboard's microphone", () => {
  const { createDictation, DICTATION_LISTENING, DICTATION_UNAVAILABLE } = VIEW_COMPOSER;
  const box = { value: "Yes,", getAttribute: () => null, setAttribute: () => {}, removeAttribute: () => {} };
  const said = [];
  const heard = [];
  let settled = 0;
  let made = null;
  class Fake {
    constructor() { made = this; this.started = false; this.aborted = false; }
    start() { this.started = true; }
    abort() { this.aborted = true; }
  }
  const deps = (recognition) => ({
    recognition: () => recognition, lang: () => "en-GB", box: () => box,
    say: (text) => said.push(text), listening: (on) => heard.push(on), settled: () => { settled += 1; },
  });
  const dictation = createDictation(deps(Fake));
  assert.equal(dictation.start(), true);
  assert.deepStrictEqual([made.started, made.lang, made.interimResults, made.continuous], [true, "en-GB", true, true]);
  assert.deepStrictEqual([said.at(-1), heard.at(-1), dictation.active()], [DICTATION_LISTENING, true, true]);
  const result = (words, isFinal) => ({ resultIndex: 0, results: [Object.assign([{ transcript: words }], { isFinal })] });
  made.onresult(result("the replica", false));
  assert.deepStrictEqual([box.value, settled], ["Yes, the replica", 0], "unsure words show, and are not kept yet");
  made.onresult(result("the replica is done", true));
  assert.deepStrictEqual([box.value, settled], ["Yes, the replica is done", 1], "settled words are kept as the draft");
  // `#1503 react-dictation-keeps-listening`: a session that ends restarts while the box stays open.
  const first = made;
  first.onend();
  assert.deepStrictEqual([heard.at(-1), said.at(-1), dictation.active()], [true, DICTATION_LISTENING, true],
    "the recognition ending stopped listening instead of restarting");
  assert.notEqual(made, first, "the ended session was not restarted with a fresh recognition");
  // Refused (no microphone, no permission): the line says to use the keyboard's.
  dictation.start();
  made.onerror({ error: "not-allowed" });
  assert.deepStrictEqual([said.at(-1), dictation.active()], [DICTATION_UNAVAILABLE, false]);
  // Stopped as the box closes, mid-utterance: the recognition is let go, the words in the box kept, and what
  // it says after (its own "aborted") changes nothing.
  dictation.start();
  made.onresult(result("and the dashboards", false));
  dictation.stop();
  assert.deepStrictEqual([made.aborted, dictation.active(), box.value], [true, false, "Yes, the replica is done and the dashboards"]);
  const quiet = said.length;
  made.onerror({ error: "aborted" });
  made.onend();
  assert.equal(said.length, quiet, "a recognition already let go still spoke");
  // No recognition in this browser at all.
  const none = createDictation(deps(null));
  assert.equal(none.start(), false);
  assert.equal(said.at(-1), DICTATION_UNAVAILABLE);
});

test("`#829 voice-page-dictation-polish`: the keyboard stays down while dictation listens, and comes back on a tap, a stop, the end or a failure", () => {
  const { createDictation } = VIEW_COMPOSER;
  const attributes = new Map();
  const box = {
    value: "",
    getAttribute: (name) => (attributes.has(name) ? attributes.get(name) : null),
    setAttribute: (name, value) => attributes.set(name, String(value)),
    removeAttribute: (name) => attributes.delete(name),
  };
  let made = null;
  class Fake {
    constructor() { made = this; }
    start() {}
    abort() {}
  }
  const deps = (recognition) => ({
    recognition: () => recognition, lang: () => "en-GB", box: () => box, say: () => {}, listening: () => {}, settled: () => {},
  });
  const mode = () => box.getAttribute("inputmode");
  const dictation = createDictation(deps(Fake));
  // Before the box takes the focus, and through the listening that follows.
  dictation.quietKeyboard();
  assert.equal(mode(), "none", "the keyboard is not kept down before the box takes the focus");
  dictation.start();
  assert.equal(mode(), "none", "the keyboard comes up while dictation listens");
  dictation.showKeyboard();
  assert.deepStrictEqual([mode(), dictation.active()], [null, true], "a tap in the box did not bring the keyboard back alone");
  // `#1503 react-dictation-keeps-listening`: a session ending restarts; the keyboard stays as the tap left it.
  made.onend();
  assert.deepStrictEqual([mode(), dictation.active()], [null, true], "a restarted session stopped listening");
  dictation.stop();
  dictation.start();
  assert.equal(mode(), "none");
  made.onerror({ error: "not-allowed" });
  made.onend();
  assert.equal(mode(), null, "the keyboard stays down after the recognition ended for good");
  dictation.start();
  made.onerror({ error: "network" });
  assert.equal(mode(), "none", "a network blip gave the keyboard back instead of riding it out");
  made.onend();
  assert.equal(mode(), "none", "a network blip let the keyboard up instead of restarting");
  dictation.stop();
  // A second reply opened while one listens: that listening stopped first, the keyboard is down before the
  // box takes the focus again.
  dictation.start();
  dictation.stop();
  dictation.quietKeyboard();
  assert.equal(mode(), "none", "a reply opened while one listened lets the keyboard up before its focus");
  dictation.start();
  dictation.stop();
  // The box's own mode is put back as it was.
  box.setAttribute("inputmode", "text");
  dictation.start();
  dictation.stop();
  assert.equal(mode(), "text", "stopping did not put the box's own inputmode back");
  // Where the browser cannot listen, the keyboard is never kept down: it is the way to speak.
  box.removeAttribute("inputmode");
  const none = createDictation(deps(null));
  none.quietKeyboard();
  assert.equal(mode(), null, "the keyboard is kept down where nothing can listen");
  // Kept down for a start that then fails: given back.
  class Refusing extends Fake { start() { throw new Error("not-allowed"); } }
  const refused = createDictation(deps(Refusing));
  refused.quietKeyboard();
  assert.equal(refused.start(), false);
  assert.equal(mode(), null, "a start that failed left the keyboard down");
});

test("`#1503 react-dictation-keeps-listening`: listening restarts across sessions until stop, send or a permission error, keeps settled words once, replaces unsure words, and stops after empty sessions", () => {
  const { createDictation, DICTATION_LISTENING, DICTATION_STOPPED, DICTATION_UNAVAILABLE, DICTATION_EMPTY_SESSION_LIMIT } = VIEW_COMPOSER;
  const box = { value: "", getAttribute: () => null, setAttribute: () => {}, removeAttribute: () => {} };
  const said = [];
  const heard = [];
  const made = [];
  let settled = 0;
  class Fake {
    constructor() { made.push(this); this.aborted = false; }
    start() {}
    abort() { this.aborted = true; }
  }
  const dictation = createDictation({
    recognition: () => Fake, lang: () => "en-GB", box: () => box,
    say: (text) => said.push(text), listening: (on) => heard.push(on), settled: () => { settled += 1; },
  });
  const result = (words, isFinal) => ({ resultIndex: 0, results: [Object.assign([{ transcript: words }], { isFinal })] });
  const endEmpty = () => made.at(-1).onend();
  // Settled words survive a restart exactly once; unsure words are replaced, never appended.
  assert.equal(dictation.start(), true);
  made.at(-1).onresult(result("hello", true));
  made.at(-1).onend();
  assert.equal(made.length, 2, "the ended session did not restart");
  assert.deepStrictEqual([dictation.active(), heard.at(-1), said.at(-1)], [true, true, DICTATION_LISTENING]);
  made.at(-1).onresult(result(" wor", false));
  assert.equal(box.value, "hello wor");
  made.at(-1).onresult(result(" world", false));
  assert.equal(box.value, "hello world", "unsure words were appended instead of replaced");
  made.at(-1).onresult(result(" world", true));
  assert.deepStrictEqual([box.value, settled], ["hello world", 2]);
  made.at(-1).onend();
  assert.equal(made.length, 3);
  made.at(-1).onresult(result(" again", true));
  assert.equal(box.value, "hello world again", "settled words were lost or duplicated across a restart");
  // A no-speech or network end restarts too; the error alone ends nothing.
  made.at(-1).onerror({ error: "no-speech" });
  assert.equal(dictation.active(), true, "no-speech ended listening before its session ended");
  made.at(-1).onend();
  assert.equal(made.length, 4, "a no-speech end did not restart");
  made.at(-1).onerror({ error: "network" });
  made.at(-1).onend();
  assert.equal(made.length, 5, "a network end did not restart");
  assert.equal(dictation.active(), true);
  // An explicit stop (the badge, Send and the box closing all stop the same way) never restarts.
  const stoppedAt = made.at(-1);
  dictation.stop();
  assert.deepStrictEqual([stoppedAt.aborted, dictation.active(), heard.at(-1), said.at(-1)], [true, false, false, DICTATION_STOPPED]);
  stoppedAt.onerror({ error: "aborted" });
  stoppedAt.onend();
  assert.equal(made.length, 5, "listening restarted after an explicit stop");
  // A permission error never restarts.
  assert.equal(dictation.start(), true);
  const refusedAt = made.at(-1);
  refusedAt.onerror({ error: "not-allowed" });
  assert.deepStrictEqual([dictation.active(), said.at(-1)], [false, DICTATION_UNAVAILABLE]);
  refusedAt.onend();
  assert.equal(made.length, 6, "listening restarted after a permission error");
  // Empty sessions are capped on their count: speech in between starts the count again.
  box.value = "";
  assert.equal(dictation.start(), true);
  for (let n = 1; n < DICTATION_EMPTY_SESSION_LIMIT; n += 1) endEmpty();
  assert.equal(dictation.active(), true, "listening stopped before the empty-session cap");
  made.at(-1).onresult(result("hi", true));
  made.at(-1).onend();
  for (let n = 1; n < DICTATION_EMPTY_SESSION_LIMIT; n += 1) endEmpty();
  assert.equal(dictation.active(), true, "a session with speech did not start the empty count again");
  endEmpty();
  assert.deepStrictEqual([dictation.active(), heard.at(-1), said.at(-1)], [false, false, DICTATION_STOPPED],
    "empty sessions past the cap did not stop with a tap-to-listen-again state");
  const count = made.length;
  made.at(-1).onend();
  assert.equal(made.length, count, "listening restarted after the empty-session cap");
});

test("`#1967 vibe-talk-reader-pause-on-any-composer`: dictation holds a playing read before any session starts, first and restarted alike", () => {
  const { createDictation } = VIEW_COMPOSER;
  const box = { value: "", getAttribute: () => null, setAttribute: () => {}, removeAttribute: () => {} };
  const order = [];
  const made = [];
  class Fake {
    constructor() { made.push(this); }
    start() { order.push("mic"); }
    abort() {}
  }
  const dictation = createDictation({
    recognition: () => Fake, lang: () => "en-GB", box: () => box,
    say: () => {}, listening: () => {}, settled: () => {},
    pauseReading: () => order.push("pause"),
  });
  assert.equal(dictation.start(), true);
  assert.deepStrictEqual(order, ["pause", "mic"], "the microphone started before the read was held");
  // A restarted session (the first ended while listening is wanted) is held first too.
  made.at(-1).onend();
  assert.deepStrictEqual(order, ["pause", "mic", "pause", "mic"], "a restarted microphone started before the read was held");
  dictation.stop();
});

test("`#3210 vt-reader-mic-toggle`: the toggle stops dictation at once, keeps its words, hears nothing late, and resumes after them", () => {
  const { createDictation, DICTATION_LISTENING, DICTATION_STOPPED } = VIEW_COMPOSER;
  const box = { value: "", getAttribute: () => null, setAttribute: () => {}, removeAttribute: () => {} };
  const said = [];
  const states = [];
  const made = [];
  class Fake {
    constructor() { made.push(this); this.aborted = false; }
    start() {}
    abort() { this.aborted = true; }
  }
  const dictation = createDictation({
    recognition: () => Fake, lang: () => "en-GB", box: () => box,
    say: (text) => said.push(text), listening: (on, offered) => states.push([on, offered]), settled: () => {},
  });
  const result = (words, isFinal = true) => ({ resultIndex: 0, results: [Object.assign([{ transcript: words }], { isFinal })] });
  assert.equal(dictation.start(), true);
  made.at(-1).onresult(result("kept words", false));
  // Off: the recognition (the only handle on the microphone it opened) is aborted at once, the
  // toggle stays offered, and a result already on its way from that session appends nothing.
  assert.equal(dictation.toggle(), false);
  assert.deepStrictEqual([made.at(-1).aborted, dictation.active(), states.at(-1), said.at(-1), box.value],
    [true, false, [false, true], DICTATION_STOPPED, "kept words"]);
  made.at(-1).onresult(result(" late words"));
  made.at(-1).onend();
  assert.deepStrictEqual([box.value, made.length], ["kept words", 1], "a stopped session was heard or restarted");
  // Typed while off, then on again: a fresh recognition, hearing after everything in the box.
  box.value = "kept words, typed";
  assert.equal(dictation.toggle(), true);
  assert.deepStrictEqual([made.length, dictation.active(), states.at(-1), said.at(-1)], [2, true, [true, true], DICTATION_LISTENING]);
  made.at(-1).onresult(result(" and resumed"));
  assert.equal(box.value, "kept words, typed and resumed");
  // No recognition, and a permission refusal, offer no toggle to resume with.
  made.at(-1).onerror({ error: "not-allowed" });
  assert.deepStrictEqual(states.at(-1), [false, false]);
  const none = createDictation({
    recognition: () => null, lang: () => "en-GB", box: () => box,
    say: () => {}, listening: (on, offered) => states.push([on, offered]), settled: () => {},
  });
  assert.equal(none.toggle(), false);
  assert.deepStrictEqual(states.at(-1), [false, false]);
});

test("`#624 voice-page-modularity`: the quoted words' and the quick-reply box's listeners mount in the page's order, reach what each names, and come down again", () => {
  const { mountQuickReplyListeners } = VIEW_COMPOSER;
  const log = [];
  const nodes = {};
  const target = (name, parentNode = null) => (nodes[name] ||= { name, parentNode, listeners: [],
    addEventListener(type, listener, options) {
      this.listeners.push({ type, listener, options });
      log.push(`listen ${name} ${type}${options && options.capture ? " capture" : ""}${options && options.passive ? " passive" : ""}`);
    },
    removeEventListener(type, listener, options) {
      this.listeners = this.listeners.filter((one) => one.type !== type || one.listener !== listener ||
        Boolean(one.options && one.options.capture) !== Boolean(options && options.capture));
    } });
  const fire = (name, type, event = {}) => nodes[name].listeners.filter((one) => one.type === type).map((one) => one.listener(event));
  const doc = target("document");
  const viewport = target("viewport");
  const event = (fields = {}) => ({ ...fields, preventDefault() { log.push(`prevent ${fields.key || fields.n}`); },
    stopPropagation() { log.push(`stop ${fields.key || fields.n}`); } });
  let open = true;
  let held = false;
  const was = globalThis.document;
  globalThis.document = doc;
  try {
    const mounted = mountQuickReplyListeners({
      byId: (id) => target(id),
      // The left column's own elements, kept apart from the page's: two columns can hold two of a name.
      leftById: (id) => target(`left:${id}`),
      noteQuoteSelection: (...args) => log.push(`note selection ${args.length}`),
      pressSelectionChip: (...args) => log.push(`chip ${args.length}`),
      dismissSelection: (...args) => log.push(`dismiss ${args.length}`),
      sendQuickReply: (...args) => { log.push(`send ${args.length}`); return "sent"; },
      cancelQuickReply: () => log.push("cancel"),
      answerQuickReplyDiscard: (discard) => log.push(`discard ${discard}`),
      closeQuickReply: () => log.push("close"),
      dockQuickReply: () => log.push("dock"),
      onBoxKey: (key) => { log.push(`box key ${key.key}`); return "composer"; },
      watchBoxInsertions: (box) => log.push(`watch ${box.name}`),
      noteQuickReplyInput: () => log.push("input"),
      showKeyboard: () => log.push("keyboard"),
      toggleDictation: () => log.push("toggle dictation"),
      stopDictation: () => log.push("stop dictation"),
      pressDraftChip: () => log.push("draft chip"),
      reactToHeldSentence: () => log.push("react"),
      quickReplyOpen: () => open,
      putDownQuickReply: () => { log.push("put down"); return true; },
      claimClick: () => log.push("claim click"),
      quickReplyListMoved: (moved) => log.push(`list moved ${moved}`),
      visualViewport: () => viewport,
      placeQuickReply: () => log.push("place box"),
      selectionHeld: () => held,
      placeSelectionChip: () => log.push("place chip"),
    });
    assert.deepStrictEqual(log, ["listen document selectionchange",
      "listen left:selection-chip mousedown", "listen left:selection-chip pointerdown", "listen left:selection-chip click", "listen left:read-steer-quote mousedown", "listen left:read-steer-quote pointerdown", "listen left:read-steer-quote click", "listen document click capture",
      "listen left:selection-chip-dismiss mousedown", "listen left:selection-chip-dismiss pointerdown", "listen left:selection-chip-dismiss click",
      "listen quick-reply-dock click", "listen quick-reply-send click", "listen quick-reply-cancel click", "listen quick-reply-discard-yes click",
      "listen quick-reply-discard-yes keydown", "listen quick-reply-discard-no keydown", "listen quick-reply-discard-no click",
      "listen quick-reply-text keydown", "watch quick-reply-text", "listen quick-reply-text input", "listen quick-reply-text pointerdown",
      "listen quick-reply-mic mousedown", "listen quick-reply-mic click", "listen quick-reply focusout", "listen left:draft-chip click", "listen read-react click",
      "listen document pointerdown capture", "listen document pointerup capture", "listen document pointercancel capture",
      "listen document scroll capture passive", "listen viewport resize",
      "listen document scroll capture passive"], "a listener was added out of the page's order");
    log.length = 0;
    fire("document", "selectionchange", event({ n: 1 }));
    fire("left:selection-chip", "mousedown", event({ n: 2 }));
    fire("left:read-steer-quote", "click", event({ n: 3 }));
    fire("left:selection-chip-dismiss", "mousedown", event({ n: 6 }));
    fire("left:selection-chip-dismiss", "pointerdown", event({ n: 6 }));
    fire("left:selection-chip-dismiss", "click", event({ n: 6 }));
    fire("quick-reply-dock", "click", event({ n: 4 }));
    fire("quick-reply-send", "click", event({ n: 4 }));
    fire("quick-reply-cancel", "click");
    fire("quick-reply-discard-yes", "click");
    fire("quick-reply-discard-no", "click");
    // Esc on the question closes the box and goes no further; another key, or Esc mid-composition, is not its.
    fire("quick-reply-discard-no", "keydown", event({ key: "Escape" }));
    fire("quick-reply-discard-yes", "keydown", event({ key: "Enter" }));
    fire("quick-reply-discard-yes", "keydown", event({ key: "Escape", isComposing: true }));
    assert.deepStrictEqual(fire("quick-reply-text", "keydown", event({ key: "Escape" })), [undefined]);
    assert.deepStrictEqual(fire("quick-reply-text", "keydown", event({ key: "Enter" })), ["composer"], "the box's key did not answer what the message boxes' keys answer");
    fire("quick-reply-text", "input");
    fire("quick-reply-text", "pointerdown");
    fire("quick-reply-mic", "mousedown", event({ n: 5 }));
    fire("quick-reply-mic", "click");
    // `#3210 vt-reader-mic-toggle`: focus moving inside the box (Tab to the toggle or Send), or to
    // nothing (a tap on its own words), keeps listening; focus leaving it for another control stops it.
    fire("quick-reply", "focusout", { relatedTarget: target("mic-label", target("quick-reply")) });
    fire("quick-reply", "focusout", { relatedTarget: null });
    fire("quick-reply", "focusout", { relatedTarget: target("read-aloud") });
    fire("left:draft-chip", "click");
    fire("read-react", "click");
    assert.deepStrictEqual(log, ["note selection 0", "prevent 2", "chip 0", "prevent 6", "stop 6", "prevent 6", "stop 6", "dismiss 0", "dock", "send 0", "cancel", "discard true", "discard false",
      "prevent Escape", "stop Escape", "close", "prevent Escape", "stop Escape", "close", "box key Enter", "input", "keyboard",
      "prevent 5", "toggle dictation", "stop dictation", "draft chip", "react"]);
    log.length = 0;
    // A tap outside puts the box down; one inside it or on any chip that opens it does not, nor any tap while it is
    // shut. The chips are the left column's, React's included, though its press is heard on the page's own.
    const inside = target("send-label", target("quick-reply"));
    fire("document", "pointerdown", { target: inside });
    for (const chip of ["selection-chip", "read-steer-quote", "draft-chip", "read-react"]) {
      fire("document", "pointerdown", { target: target(`${chip}-label`, target(`left:${chip}`)) });
    }
    assert.deepStrictEqual(log, [], "a tap in the box or on a chip put it down");
    fire("document", "pointerdown", { target: nodes["read-react"] });
    fire("document", "pointerdown", { target: target("elsewhere") });
    open = false;
    fire("document", "pointerdown", { target: target("elsewhere") });
    // `#1402 docked-cancel-putdown`. The press that put it down claims its click on the way up, once.
    fire("document", "pointerup", {});
    fire("document", "pointerup", {});
    fire("document", "scroll", { target: "channel" });
    fire("viewport", "resize");
    held = true;
    fire("document", "scroll", { target: "side" });
    assert.deepStrictEqual(log, ["put down", "put down", "claim click", "list moved channel", "place box", "list moved side", "place chip"]);
    log.length = 0;
    // `#3213`: opening on the finger's way down takes the chip away on the next frame, so the
    // click behind the touch can be retargeted to the row (or control) now under the finger --
    // in a held read that row's click started its read over the open box. That click is the
    // chip press's, wherever it lands, once. A keyboard click (no detail) is never it, and
    // where no click follows (Android) the next press lets the claim go before its own click.
    fire("left:read-steer-quote", "pointerdown", event({ n: 7, pointerType: "touch" }));
    fire("document", "click", event({ n: 8, detail: 1, target: target("row-under") }));
    fire("document", "click", event({ n: 9, detail: 1, target: target("row-under") }));
    fire("left:selection-chip", "pointerdown", event({ n: 10, pointerType: "pen" }));
    fire("document", "click", event({ n: 11, detail: 0 }));
    fire("document", "pointerdown", { target: target("elsewhere") });
    fire("document", "click", event({ n: 12, detail: 1, target: target("elsewhere") }));
    assert.deepStrictEqual(log, ["prevent 7", "chip 0", "prevent 8", "stop 8", "prevent 10", "chip 0"],
      "the click behind a chip touch was not claimed exactly once, wherever it landed");
    mounted.unmount();
    assert.ok(Object.values(nodes).every((one) => one.listeners.length === 0), "a listener outlived unmount");
  } finally {
    globalThis.document = was;
  }
});

test("`#624 voice-page-modularity`: the grow switches are drawn as kept, heard from the box that changed, three boxes fitted as typed in, and every box observed to keep Send in view, then all come down", () => {
  const { mountComposerGrowListeners, COMPOSER_GROW_IDS, COMPOSER_GROW_BOXES } = VIEW_COMPOSER;
  const log = [];
  const nodes = {};
  const target = (id) => (nodes[id] ||= { id, checked: false, listeners: [],
    addEventListener(type, listener) { this.listeners.push({ type, listener }); log.push(`listen ${id} ${type}`); },
    removeEventListener(type, listener) { this.listeners = this.listeners.filter((one) => one.type !== type || one.listener !== listener); } });
  const fire = (id, type) => nodes[id].listeners.filter((one) => one.type === type).forEach((one) => one.listener({ type }));
  const observers = [];
  class Observer {
    constructor(callback) { this.callback = callback; this.watched = []; observers.push(this); log.push("observer"); }
    observe(node) { this.watched.push(node); log.push(`observe ${node.id}`); }
    disconnect() { this.watched = []; log.push("disconnect"); }
  }
  const mounted = mountComposerGrowListeners({
    lookup: (id) => target(id),
    storedComposerGrow: () => { log.push("stored"); return true; },
    renderComposerGrow: (on) => log.push(`draw ${on}`),
    applyComposerGrow: (on, grow) => log.push(`apply ${on} ${grow.id}`),
    fitGrowingBox: (field) => log.push(`fit ${field.id}`),
    keepGrowingBoxInView: (field) => log.push(`keep ${field.id}`),
    resizeObserver: () => Observer,
  });
  assert.deepStrictEqual(log, ["stored", "draw true", ...COMPOSER_GROW_IDS.map((id) => `listen ${id} change`),
    "listen channel-compose-text input", "listen side-compose-text input", "listen reply-text input",
    "observer", ...COMPOSER_GROW_BOXES.map((id) => `observe ${id}`)], "the switches were not drawn first, or a box was missed");
  log.length = 0;
  nodes["side-compose-grow"].checked = true;
  fire("side-compose-grow", "change");
  fire("reply-grow", "change");
  fire("reply-text", "input");
  observers[0].callback([{ target: nodes["compose-text"] }, { target: nodes["side-compose-text"] }]);
  assert.deepStrictEqual(log, ["apply true side-compose-grow", "apply false reply-grow", "fit reply-text", "keep compose-text", "keep side-compose-text"]);
  log.length = 0;
  mounted.unmount();
  assert.deepStrictEqual(log, ["disconnect"]);
  assert.ok(Object.values(nodes).every((one) => one.listeners.length === 0), "a listener outlived unmount");
});

test("`#624 voice-page-modularity`: with no ResizeObserver the grow switches and the typed boxes are still heard", () => {
  const { mountComposerGrowListeners } = VIEW_COMPOSER;
  const heard = [];
  const node = (id) => ({ id, addEventListener: (type) => heard.push(`${id} ${type}`), removeEventListener() {} });
  const nothing = () => undefined;
  const mounted = mountComposerGrowListeners({ lookup: node, storedComposerGrow: () => false, renderComposerGrow: nothing,
    applyComposerGrow: nothing, fitGrowingBox: nothing, keepGrowingBoxInView: nothing, resizeObserver: () => undefined });
  assert.equal(heard.length, 7);
  mounted.unmount();
});

test("`#624 voice-page-modularity`: a message box keeps what is written, sends from its button, hears its keys and watches what is pasted, in the page's order, and comes down again", () => {
  const { mountMessageBox } = VIEW_COMPOSER;
  const log = [];
  const node = (id) => ({ id, listeners: [],
    addEventListener(type, listener) { this.listeners.push({ type, listener }); log.push(`listen ${id} ${type}`); },
    removeEventListener(type, listener) { this.listeners = this.listeners.filter((one) => one.type !== type || one.listener !== listener); } });
  const fire = (on, type, event = {}) => on.listeners.filter((one) => one.type === type).map((one) => one.listener(event));
  const box = node("channel-compose-text");
  const button = node("channel-send");
  const mounted = mountMessageBox({
    box,
    sendButton: button,
    remember: (...args) => log.push(`remember ${args.length}`),
    send: (...args) => { log.push(`send ${args.length}`); return "sending"; },
    onKey: (event) => { log.push(`key ${event.key}`); return "composer"; },
    watchBoxInsertions: (watched) => log.push(`watch ${watched.id}`),
  });
  assert.deepStrictEqual(log, ["listen channel-compose-text input", "listen channel-send click", "listen channel-compose-text keydown",
    "watch channel-compose-text"], "the box's listeners were not added in the page's order");
  log.length = 0;
  fire(box, "input", { n: 1 });
  // What Send and the keys answer reaches whoever dispatched them (a send is awaited).
  assert.deepStrictEqual(fire(button, "click", { n: 2 }), ["sending"]);
  assert.deepStrictEqual(fire(box, "keydown", { key: "Enter" }), ["composer"]);
  assert.deepStrictEqual(log, ["remember 0", "send 0", "key Enter"], "an act was handed the event, or a key not passed on");
  mounted.unmount();
  assert.deepStrictEqual([box.listeners.length, button.listeners.length], [0, 0], "a listener outlived unmount");

  // The call's box: keys and pastes only, its Send and its draft heard elsewhere.
  log.length = 0;
  const call = node("compose-text");
  mountMessageBox({ box: call, onKey: (event) => log.push(`key ${event.key}`), watchBoxInsertions: (watched) => log.push(`watch ${watched.id}`) });
  assert.deepStrictEqual(log, ["listen compose-text keydown", "watch compose-text"]);
});

test("`#624 voice-page-modularity`: the keyboard's listeners are mounted in the page's order with their guards, the first measure taken, then all come down", () => {
  const { mountKeyboardListeners } = VIEW_COMPOSER;
  const log = [];
  const nodes = {};
  const target = (id) => (nodes[id] ||= { id, listeners: [],
    addEventListener(type, listener, options) { this.listeners.push({ type, listener }); log.push(`listen ${id} ${type}${options && options.capture ? " capture" : ""}${options && options.passive ? " passive" : ""}`); },
    removeEventListener(type, listener) { this.listeners = this.listeners.filter((one) => one.type !== type || one.listener !== listener); } });
  const fire = (id, type, event = { type }) => nodes[id].listeners.filter((one) => one.type === type).map((one) => one.listener(event));
  const act = (name) => (...args) => { log.push(`${name} ${args.length}`); return name; };
  const was = globalThis.document;
  globalThis.document = target("document");
  try {
    const keys = mountKeyboardListeners({
      lookup: (id) => target(id), leftLookup: (id) => target(`left:${id}`),
      windowTarget: () => target("window"), visualViewport: () => target("viewport"), virtualKeyboard: () => target("virtual"),
      columnsResizeAsk: act("columns"), noteKeyboard: act("note"), noteKeyboardReader: act("reader"),
      settleOnScroll: act("settle"), applyKeyboardDebug: act("debug"), keyboardDebugChecked: () => { log.push("checked 0"); return true; },
      showKeyboardDebug: act("show debug"), afterThisTask: (run) => { log.push("later 0"); run(); },
    });
    assert.deepStrictEqual(log, ["listen window resize", "listen viewport resize", "listen viewport scroll",
      "listen left:scroll-area scroll passive", "listen left:side-scroll scroll passive", "listen window scroll passive",
      "listen document touchstart capture passive", "listen document pointerdown capture passive",
      "listen document wheel capture passive", "listen keyboard-debug change", "show debug 0", "listen virtual geometrychange",
      "listen document focusin", "listen document focusout", "note 0"], "mounted out of the page's order");
    log.length = 0;
    fire("window", "resize"); fire("viewport", "scroll"); fire("left:scroll-area", "scroll"); fire("document", "wheel");
    fire("keyboard-debug", "change"); fire("virtual", "geometrychange"); fire("document", "focusin");
    assert.deepStrictEqual(log, ["columns 0", "note 0", "settle 0", "reader 0", "checked 0", "debug 1", "note 0", "later 0", "note 0"]);
    keys.unmount();
    assert.ok(Object.values(nodes).every((one) => one.listeners.length === 0), "a listener outlived unmount");
  } finally {
    globalThis.document = was;
  }
});

test("`#624 voice-page-modularity`: with no visual viewport the keyboard hears the window's resize, and with no window nothing at all", () => {
  const { mountKeyboardListeners } = VIEW_COMPOSER;
  const log = [];
  const nodes = {};
  const target = (id) => (nodes[id] ||= { id, listeners: [],
    addEventListener(type, listener) { this.listeners.push({ type, listener }); log.push(`listen ${id} ${type}`); },
    removeEventListener(type, listener) { this.listeners = this.listeners.filter((one) => one.type !== type || one.listener !== listener); } });
  const idle = () => {};
  const was = globalThis.document;
  globalThis.document = target("document");
  try {
    const deps = (over) => ({ lookup: (id) => target(id), leftLookup: (id) => target(`left:${id}`),
      windowTarget: () => target("window"), visualViewport: () => null, virtualKeyboard: () => null,
      columnsResizeAsk: idle, noteKeyboard: () => log.push("note"), noteKeyboardReader: idle, settleOnScroll: idle,
      applyKeyboardDebug: idle, keyboardDebugChecked: () => false, showKeyboardDebug: idle, afterThisTask: (run) => run(), ...over });
    const keys = mountKeyboardListeners(deps({}));
    assert.deepStrictEqual(log.filter((line) => line.startsWith("listen window")), ["listen window resize", "listen window resize", "listen window scroll"]);
    keys.unmount();
    log.length = 0;
    const none = mountKeyboardListeners(deps({ windowTarget: () => null }));
    assert.deepStrictEqual(log.filter((line) => line.startsWith("listen window")), []);
    none.unmount();
  } finally {
    globalThis.document = was;
  }
});

test("`#624 voice-page-modularity`: the boxes' Enter is said in Settings and on the return key, and the reply box grows in its own list", () => {
  const { createComposerBoxes } = VIEW_COMPOSER;
  const els = new Map();
  const el = (id) => {
    if (!els.has(id)) els.set(id, { id, hidden: false, checked: false, textContent: "", attrs: {}, setAttribute(k, v) { this.attrs[k] = v; } });
    return els.get(id);
  };
  let sends = false;
  let active = null;
  const boxes = createComposerBoxes({
    el,
    leftEl: (id) => el(id),
    replyScroller: () => el("reply-scroller"),
    atBottom: () => true,
    followFoot: () => {},
    activeElement: () => active,
    screen: () => "main",
    nudge: (area, delta) => { area.scrollTop += delta; },
    toPosition: (area, top) => { area.scrollTop = top; },
    bottomSlack: 24,
    fieldSizing: false,
    keepGrow: () => {},
    storedGrow: () => false,
    enterSendsCurrent: () => sends,
    platform: () => "MacIntel",
    noteInsertion: () => {},
  });
  boxes.renderEnterSends();
  assert.equal(el("enter-sends-hint").textContent, "Cmd+Enter sends. Enter starts a new line.");
  assert.equal(el("compose-text").attrs.enterkeyhint, "enter");
  sends = true;
  boxes.renderEnterSends();
  assert.match(el("enter-sends-hint").textContent, /^Shift\+Enter starts a new line/);
  assert.equal(el("compose-text").attrs.enterkeyhint, "send", "the return key did not say send while Enter sends");
  assert.equal(boxes.growingBoxList({ id: "reply-text" }), el("reply-scroller"), "the reply box did not grow in its own list");
  assert.equal(boxes.growingBoxList({ id: "side-compose-text" }), el("side-scroll"));
  assert.equal(boxes.modKeyName(), "Cmd");
  const writtenArea = el("scroll-area");
  writtenArea.clientHeight = 400;
  writtenArea.scrollTop = 0;
  writtenArea.getBoundingClientRect = () => ({ top: 0 });
  const writtenBox = el("channel-composer");
  writtenBox.parentNode = writtenArea;
  writtenBox.getBoundingClientRect = () => ({ top: 500, bottom: 520, height: 20 });
  active = el("channel-compose-text");
  assert.equal(boxes.boxBeingWritten(writtenArea), writtenBox, "the box being written in was not found");
  assert.equal(boxes.keepWrittenBox(writtenArea, { list: 600 }, { list: 400 }), true, "the written box was not kept in view as the list shrank");
  assert.equal(writtenArea.scrollTop, 120, "the written box was not brought whole into the shrunken list");
  assert.equal(boxes.keepWrittenBox(writtenArea, { list: 400 }, { list: 400 }), false, "a list that did not shrink moved its reader");
});

test("the keyboard debug choice is kept on this device, absent off, and shown either way", () => {
  const kept = [];
  const held = new Map();
  const shown = [];
  const debug = VIEW_COMPOSER.createKeyboardDebug({
    deviceSettings: () => ({
      get: () => held.get("v") === true,
      keep: (_descriptor, value) => { kept.push(value); held.set("v", value); },
    }),
    keyboardDebugSetting: "descriptor",
    showKeyboardDebug: (on) => shown.push(on),
  });
  assert.equal(debug.storedKeyboardDebug(), false, "absent reads as off");
  debug.applyKeyboardDebug(true);
  assert.deepEqual([kept, shown], [[true], [true]]);
  assert.equal(debug.storedKeyboardDebug(), true);
  debug.applyKeyboardDebug(false);
  assert.deepEqual(shown, [true, false], "a refused keep still draws it for this session");
});

test("ios-keyboard-send: every box that sends is in COMPOSER_FIELDS, quick reply and Discuss included", () => {
  const { COMPOSER_FIELDS, isComposer } = VIEW_COMPOSER;
  const sending = ["compose-text", "channel-compose-text", "side-compose-text", "reply-text", "quick-reply-text", "discuss-followup"];
  assert.deepStrictEqual([...COMPOSER_FIELDS].sort(), [...sending].sort(),
    "a box that sends is missing from COMPOSER_FIELDS, so its return key is never named");
  for (const id of sending) assert.equal(isComposer({ id }), true, `#${id} is not read as a composer`);
  assert.equal(isComposer({ id: "read-speed-box" }), false, "a box that never sends was read as a composer");
});

test("ios-keyboard-send: the return key and input mode say what Enter does, in every sending box", () => {
  const { createComposerBoxes } = VIEW_COMPOSER;
  const els = new Map();
  const el = (id) => {
    if (!els.has(id)) {
      els.set(id, { id, hidden: false, checked: false, textContent: "", attrs: {},
        setAttribute(k, v) { this.attrs[k] = v; }, getAttribute(k) { return k in this.attrs ? this.attrs[k] : null; },
        removeAttribute(k) { delete this.attrs[k]; } });
    }
    return els.get(id);
  };
  let sends = true;
  const boxes = createComposerBoxes({
    el, leftEl: (id) => el(id), replyScroller: () => el("reply-scroller"),
    atBottom: () => true, followFoot: () => {}, nudge: () => {}, toPosition: () => {},
    activeElement: () => null, screen: () => "main", bottomSlack: 24, fieldSizing: false,
    keepGrow: () => {}, storedGrow: () => false, enterSendsCurrent: () => sends,
    platform: () => "iPhone", noteInsertion: () => {},
  });
  const sending = ["compose-text", "channel-compose-text", "side-compose-text", "reply-text", "quick-reply-text", "discuss-followup"];
  boxes.renderEnterSends();
  for (const id of sending) {
    assert.equal(el(id).attrs.enterkeyhint, "send", `#${id} did not ask the keyboard for Send while Enter sends`);
    assert.equal(el(id).attrs.inputmode, "text", `#${id} did not keep a text keyboard while Enter sends`);
  }
  sends = false;
  boxes.renderEnterSends();
  for (const id of sending) {
    assert.equal(el(id).attrs.enterkeyhint, "enter", `#${id} still asked for Send with Enter to send off`);
    assert.equal(el(id).attrs.inputmode, "text", `#${id} lost its text keyboard with Enter to send off`);
  }
  // Dictation holding the keyboard down (`inputmode="none"`) is not undone by saying what Enter does.
  el("channel-compose-text").attrs.inputmode = "none";
  sends = true;
  boxes.renderEnterSends();
  assert.equal(el("channel-compose-text").attrs.enterkeyhint, "send");
  assert.equal(el("channel-compose-text").attrs.inputmode, "none", "saying what Enter does brought the keyboard back over dictation");
});

test("ios-keyboard-send: a Send stands at the keyboard's top while the row's own Send is under it, and only then", () => {
  const { createOnScreenKeyboard } = VIEW_COMPOSER;
  const root = { clientWidth: 390, clientHeight: 844, setAttribute: () => {}, getAttribute: () => null, style: { setProperty: () => {} } };
  const corner = { id: "keyboard-send", hidden: true, style: {} };
  // The row's Send, below the shrunk viewport until the reader scrolls to it.
  let sendRect = { top: 700, bottom: 744 };
  let pressed = 0;
  const normal = { id: "channel-send", disabled: false, getBoundingClientRect: () => sendRect, click() { pressed += 1; } };
  const field = { tagName: "TEXTAREA", id: "channel-compose-text", type: "textarea", isContentEditable: false, getClientRects: () => [{}] };
  const els = { "read-speed-box": { id: "read-speed-box" }, "speed-popover": { hidden: true },
    "keyboard-debug": { checked: false }, "keyboard-debug-readout": { hidden: true, style: {} } };
  // No keyboard: the full height. Up: 844 -> 460 with no pan, so the keyboard's top is at 460
  // and its foot stands 384px above the layout viewport's foot.
  let viewport = { height: 844, scale: 1, offsetTop: 0 };
  const keyboard = createOnScreenKeyboard({
    clock: { setTimeout: () => 0, clearTimeout: () => {} },
    lookup: (id) => els[id] || { id, getClientRects: () => [] }, el: (id) => els[id],
    viewport: () => viewport, innerHeight: () => 844, scrollY: () => 0, root: () => root,
    activeElement: () => field, virtualKeyboard: () => undefined, computedStyle: () => null,
    closeSpeedPopover: () => {}, nudge: () => {}, toFoot: () => {},
    cornerSend: () => corner,
    normalSend: () => normal,
  });
  keyboard.noteKeyboard();
  assert.equal(corner.hidden, true, "the corner Send stood with no keyboard up");
  viewport = { height: 460, scale: 1, offsetTop: 0 };
  keyboard.noteKeyboard();
  assert.equal(corner.hidden, false, "no Send stood above the keyboard while the row's Send was under it");
  assert.equal(corner.style.bottom, "392px", "the corner Send did not stand at the keyboard's top edge");
  assert.equal(keyboard.pressCornerSend(), true, "the corner Send did not press the box's own Send");
  assert.equal(pressed, 1);
  // The reader scrolled the row's Send into the visible part: no second Send over it.
  sendRect = { top: 400, bottom: 444 };
  keyboard.noteKeyboard();
  assert.equal(corner.hidden, true, "a second Send stood over the row's own, already on screen");
  assert.equal(keyboard.pressCornerSend(), false, "a hidden corner Send still sent");
  assert.equal(pressed, 1);
  // The keyboard going down takes the corner Send with it.
  sendRect = { top: 700, bottom: 744 };
  viewport = { height: 844, scale: 1, offsetTop: 0 };
  keyboard.noteKeyboard();
  assert.equal(corner.hidden, true, "the corner Send outlived the keyboard");
});

test("inline-reply-keyboard-clutter: no corner Send over a reply Send already half on screen", () => {
  const { createOnScreenKeyboard } = VIEW_COMPOSER;
  const root = { clientWidth: 390, clientHeight: 844, setAttribute: () => {}, getAttribute: () => null, style: { setProperty: () => {} } };
  const corner = { id: "keyboard-send", hidden: true, style: {} };
  // The reply's Send, straddling the keyboard's top at 460: its upper half on screen, its
  // lower half under the keys. The reply in the stream is never fitted, so this is where it
  // rests while its box is written in (`#1680`, the owner's screenshot).
  let sendRect = { top: 430, bottom: 474 };
  let pressed = 0;
  const normal = { id: "reply-send", disabled: false, getBoundingClientRect: () => sendRect, click() { pressed += 1; } };
  const field = { tagName: "TEXTAREA", id: "reply-text", type: "textarea", isContentEditable: false, getClientRects: () => [{}] };
  const els = { "read-speed-box": { id: "read-speed-box" }, "speed-popover": { hidden: true },
    "keyboard-debug": { checked: false }, "keyboard-debug-readout": { hidden: true, style: {} } };
  const keyboard = createOnScreenKeyboard({
    clock: { setTimeout: () => 0, clearTimeout: () => {} },
    lookup: (id) => els[id] || { id, getClientRects: () => [] }, el: (id) => els[id],
    viewport: () => ({ height: 460, scale: 1, offsetTop: 0 }), innerHeight: () => 844, scrollY: () => 0, root: () => root,
    activeElement: () => field, virtualKeyboard: () => undefined, computedStyle: () => null,
    closeSpeedPopover: () => {}, nudge: () => {}, toFoot: () => {},
    cornerSend: () => corner,
    normalSend: () => normal,
  });
  keyboard.noteKeyboard();
  assert.equal(corner.hidden, true, "a second Send stood over the reply's Send, half of it already on screen");
  assert.equal(keyboard.pressCornerSend(), false, "a hidden corner Send still sent the reply");
  assert.equal(pressed, 0);
  // Scrolled wholly under the keyboard, the reply's Send is the corner Send's to press.
  sendRect = { top: 700, bottom: 744 };
  keyboard.noteKeyboard();
  assert.equal(corner.hidden, false, "no Send stood above the keyboard with the reply's own wholly under it");
  assert.equal(keyboard.pressCornerSend(), true, "the corner Send did not press the reply's own Send");
  assert.equal(pressed, 1);
  // The browser's reveal scroll then brings the reply's Send up under it: the corner Send
  // stands down on the scroll itself, with no new measure of the keyboard.
  sendRect = { top: 400, bottom: 444 };
  keyboard.settleOnScroll();
  assert.equal(corner.hidden, true, "the corner Send stood on over the reply's Send the reveal scroll brought up");
  assert.equal(keyboard.pressCornerSend(), false);
  assert.equal(pressed, 1);
});

test("ios-keyboard-send: the call's box gets no corner Send, its own standing in the dock over the keyboard", () => {
  const { createOnScreenKeyboard } = VIEW_COMPOSER;
  const root = { clientWidth: 390, clientHeight: 844, setAttribute: () => {}, getAttribute: () => null, style: { setProperty: () => {} } };
  const corner = { id: "keyboard-send", hidden: true, style: {} };
  const field = { tagName: "TEXTAREA", id: "compose-text", type: "textarea", isContentEditable: false, getClientRects: () => [{}] };
  const els = { "read-speed-box": { id: "read-speed-box" }, "speed-popover": { hidden: true },
    "keyboard-debug": { checked: false }, "keyboard-debug-readout": { hidden: true, style: {} } };
  const keyboard = createOnScreenKeyboard({
    clock: { setTimeout: () => 0, clearTimeout: () => {} },
    lookup: (id) => els[id] || { id, getClientRects: () => [] }, el: (id) => els[id],
    viewport: () => ({ height: 460, scale: 1, offsetTop: 0 }), innerHeight: () => 844, scrollY: () => 0, root: () => root,
    activeElement: () => field, virtualKeyboard: () => undefined, computedStyle: () => null,
    closeSpeedPopover: () => {}, nudge: () => {}, toFoot: () => {},
    cornerSend: () => corner, normalSend: () => null,
  });
  keyboard.noteKeyboard();
  assert.equal(corner.hidden, true, "a corner Send stood over the call's dock, which already holds its Send");
  assert.equal(keyboard.pressCornerSend(), false);
});
