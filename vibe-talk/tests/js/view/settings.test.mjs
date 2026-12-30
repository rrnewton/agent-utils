// Tests for web/src/view/settings/ on its own: the module built as the page build builds it and held
// directly, handed elements of its own with no page around them (`#624 voice-page-modularity`). The
// whole page's Settings and Help, folded, are tested in ../page/settings.mjs.

import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

import { moduleForTests } from "../../../web/build.mjs";

/** The Settings and Help screens as the DOM draws them (web/src/view/settings). */
const VIEW_SETTINGS = await moduleForTests("src/view/settings/index.ts");
/** The lists the folds are drawn from (web/src/present/settings). */
const PRESENT_SETTINGS = await moduleForTests("src/present/settings/index.ts");

/** An element with attributes, listeners, a parent and `hidden`: what the folds touch. */
class Node {
  constructor(id, parentNode = null) {
    this.id = id;
    this.parentNode = parentNode;
    this.hidden = false;
    this.open = false;
    this.textContent = "";
    this.attributes = new Map();
    this.listeners = new Map();
    this.scrolled = [];
  }
  getAttribute(name) {
    return this.attributes.has(name) ? this.attributes.get(name) : null;
  }
  setAttribute(name, value) {
    this.attributes.set(name, String(value));
  }
  removeAttribute(name) {
    this.attributes.delete(name);
  }
  addEventListener(type, listener) {
    (this.listeners.get(type) || this.listeners.set(type, []).get(type)).push(listener);
  }
  fire(type) {
    for (const listener of this.listeners.get(type) || []) listener({ type });
  }
  scrollIntoView(how) {
    this.scrolled.push(how);
  }
}

/** Settings with every fold's button and body, each group inside its own section's body. */
function settingsPage() {
  const nodes = new Map();
  const screen = new Node("screen-settings");
  nodes.set("fold-settings-all", new Node("fold-settings-all", screen));
  let section = screen;
  for (const slug of PRESENT_SETTINGS.SETTINGS_FOLDS) {
    const parent = slug.startsWith("settings-") ? screen : section;
    const button = new Node(`fold-${slug}`, parent);
    const body = new Node(`fold-${slug}-body`, parent);
    nodes.set(button.id, button);
    nodes.set(body.id, body);
    if (slug.startsWith("settings-")) section = body;
  }
  let closed = 0;
  const folds = VIEW_SETTINGS.mountSettingsFolds({ intoView: (element, block, inline) => { if (typeof element.scrollIntoView === "function") element.scrollIntoView(inline === undefined ? { block } : { block, inline }); }, lookup: (id) => nodes.get(id), closeDismissed: () => { closed += 1; } });
  return { nodes, folds, closed: () => closed };
}

test("`#624 voice-page-modularity`: Settings mounts folded, a heading opens and folds its group, and Expand all counts only the folds on the page", () => {
  const { nodes, folds, closed } = settingsPage();
  const all = nodes.get("fold-settings-all");
  for (const slug of PRESENT_SETTINGS.SETTINGS_FOLDS) {
    assert.equal(nodes.get(`fold-${slug}`).getAttribute("aria-expanded"), "false");
    assert.equal(nodes.get(`fold-${slug}-body`).getAttribute("hidden"), "until-found");
  }
  assert.equal(all.textContent, "Expand all");
  nodes.get("fold-microphone").fire("click");
  assert.equal(folds.open("microphone"), true);
  assert.equal(nodes.get("fold-microphone-body").getAttribute("hidden"), null);
  assert.deepStrictEqual(nodes.get("fold-microphone").scrolled, [{ block: "nearest" }], "the heading pressed was not kept in view");
  // Folding a fold that holds the pop-out closes it; another fold does not.
  nodes.get("fold-dismissed").fire("click");
  nodes.get("fold-dismissed").fire("click");
  assert.equal(closed(), 1);
  // The browser's find opens a body: the button says so.
  nodes.get("fold-debug-body").fire("beforematch");
  assert.equal(folds.open("debug"), true);
  // A group hidden is not on the page, and Expand all does not wait for it.
  nodes.get("fold-settings-all").fire("click");
  assert.equal(all.textContent, "Fold all");
  folds.set("message-cache", false);
  assert.equal(all.textContent, "Expand all");
  nodes.get("fold-message-cache").parentNode.hidden = true;
  assert.equal(folds.shown("message-cache"), true, "a folded body around it is not hiding it");
  const group = new Node("message-cache-group", nodes.get("fold-message-cache").parentNode);
  group.hidden = true;
  nodes.get("fold-message-cache").parentNode = group;
  assert.equal(folds.shown("message-cache"), false);
  folds.renderAll();
  assert.equal(all.textContent, "Fold all");
  // Fold all folds every fold, the hidden one's too, and closes the pop-out.
  all.fire("click");
  for (const slug of PRESENT_SETTINGS.SETTINGS_FOLDS) assert.equal(folds.open(slug), false, `Fold all left ${slug} open`);
  assert.equal(closed(), 2);
});

test("`#624 voice-page-modularity`: Help opens at one entry, folds the rest, and its button counts only the entries on the screen", () => {
  const nodes = new Map([["fold-help", new Node("fold-help")]]);
  for (const slug of PRESENT_SETTINGS.helpEntrySlugs()) nodes.set(`help-${slug}`, new Node(`help-${slug}`));
  const help = VIEW_SETTINGS.mountHelpFolds({ intoView: (element, block, inline) => { if (typeof element.scrollIntoView === "function") element.scrollIntoView(inline === undefined ? { block } : { block, inline }); }, lookup: (id) => nodes.get(id), byId: (id) => nodes.get(id) || null });
  const button = nodes.get("fold-help");
  assert.equal(help.entries().length, PRESENT_SETTINGS.HELP_TOPICS.length + 2);
  help.openAt("keyboard");
  assert.deepStrictEqual(help.entries().filter((entry) => entry.open).map((entry) => entry.id), ["help-keyboard"]);
  assert.deepStrictEqual(nodes.get("help-keyboard").scrolled, [{ block: "start" }]);
  assert.equal(button.textContent, "Expand all");
  button.fire("click");
  assert.ok(help.entries().every((entry) => entry.open));
  assert.equal(button.textContent, "Fold all");
  // An entry the reader folds is heard; a hidden one is not counted.
  nodes.get("help-storage").open = false;
  nodes.get("help-storage").fire("toggle");
  assert.equal(button.textContent, "Expand all");
  nodes.get("help-storage").hidden = true;
  help.render();
  assert.equal(button.textContent, "Fold all");
  // No slug: every entry folded, nothing scrolled to.
  help.openAt(null);
  assert.ok(help.entries().every((entry) => !entry.open));
  assert.deepStrictEqual(nodes.get("help-keyboard").scrolled, [{ block: "start" }]);
});

test("`#624 voice-page-modularity`: Save marks itself, puts itself back after a save, and a revert waiting is dropped when it is marked again", () => {
  const { mountSaveTokenButton } = VIEW_SETTINGS;
  const button = { textContent: "Save token", className: "", disabled: false };
  const looked = [];
  const timers = new Map();
  let next = 0;
  const save = mountSaveTokenButton({
    lookup: (id) => { looked.push(id); return button; },
    setTimeout: (run, ms) => { next += 1; timers.set(next, { run, ms }); return next; },
    clearTimeout: (timer) => { timers.delete(timer); },
  });
  assert.deepStrictEqual(looked, [], "mounting it touched the page");
  save.markSave("Saving…", "", true);
  assert.deepStrictEqual([button.textContent, button.className, button.disabled, looked], ["Saving…", "", true, ["save-token"]]);
  let reverted = 0;
  const revert = () => { reverted += 1; save.markSave("Save token", "", false); };
  save.markSave("Saved", "ok", false);
  save.revertLater(revert, 2500);
  assert.deepStrictEqual([...timers.values()].map(({ ms }) => ms), [2500]);
  // Marked again before it fires: the revert waiting is dropped.
  save.markSave("Saving…", "", true);
  assert.equal(timers.size, 0, "a second mark left the revert waiting");
  save.markSave("Saved", "ok", false);
  save.revertLater(revert, 2500);
  const [[handle, { run }]] = [...timers.entries()];
  timers.delete(handle);
  run();
  assert.deepStrictEqual([reverted, button.textContent, button.className, button.disabled], [1, "Save token", "", false]);
});

test("`#624 voice-page-modularity`: the screen's sliders, steps, reload and grip mount in the page's order, the build said between them, reach what each names, and come down again", () => {
  const { mountScreenControls } = VIEW_SETTINGS;
  const log = [];
  const nodes = {};
  const target = (id) => (nodes[id] ||= { id, value: `${id} value`, listeners: [],
    blur() { log.push(`blur ${id}`); },
    addEventListener(type, listener) { this.listeners.push({ type, listener }); log.push(`listen ${id} ${type}`); },
    removeEventListener(type, listener) { this.listeners = this.listeners.filter((one) => one.type !== type || one.listener !== listener); } });
  const fire = (id, type, event = {}) => nodes[id].listeners.filter((one) => one.type === type).forEach((one) => one.listener(event));
  const said = (name) => (...args) => log.push(`${name} ${args.map((one) => (one && one.n) || one).join(" ")}`.trim());
  const controls = mountScreenControls({
    lookup: (id) => target(id),
    readingWidthChanged: said("width"),
    textSizeChanged: said("size"),
    stepTextSize: said("size step"),
    collapsedLinesChanged: said("lines"),
    stepCollapsedLines: said("lines step"),
    cardMaxLinesChanged: said("card"),
    stepCardMaxLines: said("card step"),
    reloadPage: said("reload"),
    showPageBuild: said("show build"),
    quoteReadPercentChanged: said("quote"),
    stepQuoteReadPercent: said("quote step"),
    markReadFirstPercentChanged: said("first"),
    stepMarkReadFirstPercent: said("first step"),
    markReadLongWordsChanged: said("long"),
    stepMarkReadLongWords: said("long step"),
    gripDown: said("grip down"),
    gripMove: said("grip move"),
    gripUp: said("grip up"),
    gripKey: said("grip key"),
  });
  assert.deepStrictEqual(log, ["listen reading-width input", "listen msg-scale input", "listen msg-scale-smaller click",
    "listen msg-scale-larger click", "listen collapsed-lines input", "listen collapsed-lines-smaller click", "listen collapsed-lines-larger click",
    "listen card-max-lines input", "listen page-update click", "listen settings-page-update click", "show build", "listen card-max-lines-smaller click",
    "listen card-max-lines-larger click", "listen quote-read-percent input", "listen quote-read-percent-smaller click",
    "listen quote-read-percent-larger click", "listen mark-read-first-percent change", "listen mark-read-first-percent keydown",
    "listen mark-read-long-words change", "listen mark-read-long-words keydown",
    "listen width-grip pointerdown", "listen width-grip pointermove", "listen width-grip pointerup",
    "listen width-grip pointercancel", "listen width-grip keydown"], "a listener was added out of the page's order, or the build said elsewhere");
  log.length = 0;
  // A slider says its value as it is when it moves, not as it was at the mount.
  const moved = { "reading-width": "72", "msg-scale": "110", "collapsed-lines": "5", "card-max-lines": "4", "quote-read-percent": "60",
    "mark-read-first-percent": "40", "mark-read-long-words": "250" };
  for (const [id, now] of Object.entries(moved)) {
    nodes[id].value = now;
    fire(id, "input");
  }
  // The first-share fields commit on change, and Enter blurs so the change lands (#1562).
  fire("mark-read-first-percent", "change");
  fire("mark-read-long-words", "change");
  fire("mark-read-first-percent", "keydown", { key: "Enter" });
  fire("mark-read-long-words", "keydown", { key: "Enter" });
  fire("mark-read-first-percent", "keydown", { key: "a" });
  for (const id of ["msg-scale", "collapsed-lines", "card-max-lines", "quote-read-percent"]) {
    fire(`${id}-smaller`, "click");
    fire(`${id}-larger`, "click");
  }
  fire("page-update", "click", { n: "press" });
  // `#2297 vibe-talk-settings-header-layout`: Settings' own update chip reloads the same way.
  fire("settings-page-update", "click", { n: "press" });
  fire("width-grip", "pointerdown", { n: "down" });
  fire("width-grip", "pointermove", { n: "move" });
  fire("width-grip", "pointerup", { n: "up" });
  fire("width-grip", "pointercancel", { n: "cancel" });
  fire("width-grip", "keydown", { n: "ArrowLeft" });
  assert.deepStrictEqual(log, ["width 72", "size 110", "lines 5", "card 4", "quote 60", "first 40", "long 250", "blur mark-read-first-percent", "blur mark-read-long-words", "size step -1", "size step 1", "lines step -1", "lines step 1", "card step -1", "card step 1",
    "quote step -1", "quote step 1", "reload", "reload", "grip down down", "grip move move", "grip up", "grip up", "grip key ArrowLeft"]);
  controls.unmount();
  assert.ok(Object.values(nodes).every((one) => one.listeners.length === 0), "a listener outlived unmount");
});

test("`#624 voice-page-modularity`: Settings' switches and choices are restored as kept before they are heard, in the page's order, reach what each names, and come down again", () => {
  const { mountSettingsSwitches } = VIEW_SETTINGS;
  const log = [];
  const nodes = {};
  const target = (id) => (nodes[id] ||= { id, value: "", checked: undefined, listeners: [],
    addEventListener(type, listener) { this.listeners.push({ type, listener }); log.push(`listen ${id} ${type}`); },
    removeEventListener(type, listener) { this.listeners = this.listeners.filter((one) => one.type !== type || one.listener !== listener); } });
  const fire = (id, type) => nodes[id].listeners.filter((one) => one.type === type).forEach((one) => one.listener({ type }));
  const said = (name, answer) => (...args) => { log.push(`${name}${args.length ? ` ${args.join(" ")}` : ""}`); return answer; };
  const media = target("media");
  const switches = mountSettingsSwitches({
    lookup: (id) => target(id),
    storedMicSettings: said("stored mic", { echoCancellation: false, noiseSuppression: true, autoGainControl: false }),
    micSettingsChanged: said("mic changed"),
    refreshAudioDevices: said("refresh devices"),
    audioDevicesChanged: said("devices changed"),
    renderAudioRoute: said("say route"),
    mediaDevices: () => media,
    storedBarPlacement: said("stored bar", "top"),
    barPlacementChanged: said("bar changed"),
    storedSlackOpen: said("stored slack", "app"),
    slackOpenChanged: said("slack changed"),
    storedMessageLoading: said("stored loading", "eager"),
    messageLoadingChanged: said("loading changed"),
    cycleReadNew: said("cycle read new"),
    chooseReadNew: said("choose read new"),
    renderReadNew: said("say read new"),
    renderLiveState: said("say live"),
    resumeWanted: said("stored resume", true),
    resumeToggled: said("resume toggled"),
  });
  assert.deepStrictEqual(log, ["stored mic", "listen mic-echo-cancellation change", "listen mic-noise-suppression change", "listen mic-auto-gain change",
    "refresh devices", "listen audio-input-device change", "listen audio-output-device change", "listen audio-route-toggle change", "listen media devicechange",
    "stored bar", "listen bar-placement change", "stored slack", "listen slack-open-in change",
    "stored loading", "listen message-loading change", "listen read-new click", "listen relay-to-agent change",
    "say read new", "say live", "stored resume", "listen resume-toggle change"], "a control was restored or heard out of the page's order");
  assert.deepStrictEqual(["mic-echo-cancellation", "mic-noise-suppression", "mic-auto-gain"].map((id) => nodes[id].checked), [false, true, false]);
  assert.deepStrictEqual([nodes["bar-placement"].value, nodes["slack-open-in"].value, nodes["message-loading"].value, nodes["resume-toggle"].checked], ["top", "app", "eager", true],
    "a choice was not restored as kept");
  log.length = 0;
  fire("mic-noise-suppression", "change");
  fire("audio-input-device", "change");
  fire("audio-output-device", "change");
  fire("audio-route-toggle", "change");
  fire("media", "devicechange");
  fire("bar-placement", "change");
  fire("slack-open-in", "change");
  fire("message-loading", "change");
  fire("read-new", "click");
  // The select names its mode as it is when it changes.
  nodes["relay-to-agent"].value = "gist";
  fire("relay-to-agent", "change");
  fire("resume-toggle", "change");
  assert.deepStrictEqual(log, ["mic changed", "devices changed", "devices changed", "say route", "refresh devices", "say route", "bar changed",
    "slack changed", "loading changed", "cycle read new", "choose read new gist", "resume toggled"]);
  switches.unmount();
  assert.ok(Object.values(nodes).every((one) => one.listeners.length === 0), "a listener outlived unmount");
});

test("`#624 voice-page-modularity`: Settings' switches mount where the browser has no media devices to listen to", () => {
  const { mountSettingsSwitches } = VIEW_SETTINGS;
  const heard = [];
  const node = () => ({ value: "", addEventListener: (type) => heard.push(type), removeEventListener() {} });
  const nothing = () => undefined;
  mountSettingsSwitches({
    lookup: node, storedMicSettings: () => ({ echoCancellation: true, noiseSuppression: true, autoGainControl: true }),
    micSettingsChanged: nothing, refreshAudioDevices: nothing, audioDevicesChanged: nothing, renderAudioRoute: nothing,
    mediaDevices: () => undefined, storedBarPlacement: () => "bottom", barPlacementChanged: nothing, storedSlackOpen: () => "browser",
    slackOpenChanged: nothing, storedMessageLoading: () => "balanced", messageLoadingChanged: nothing, cycleReadNew: nothing, chooseReadNew: nothing, renderReadNew: nothing, renderLiveState: nothing,
    resumeWanted: () => false, resumeToggled: nothing,
  });
  assert.ok(!heard.includes("devicechange"), "a device change was listened for with no media devices");
});

test("`#624 voice-page-modularity`: every setting is restored as kept, once, in the page's order", () => {
  const { restoreStoredSettings } = VIEW_SETTINGS;
  const order = ["appearance", "readingWidth", "textSize", "collapsedLines", "cardMaxLines", "quoteReadPercent", "markRead", "readSpeed", "ownRead", "combine",
    "hideEmpty", "showSystem", "richHeaders", "inAppLinks", "openInView", "afterDone", "summarizeCollapsed", "enterSends"];
  const log = [];
  const deps = Object.fromEntries([...order].reverse().map((name) => [name, (...args) => log.push(`${name}${args.length ? ` ${args.length}` : ""}`)]));
  assert.equal(restoreStoredSettings(deps), undefined);
  assert.deepStrictEqual(log, order, "a setting was restored out of the page's order, twice, or handed something");
});

test("`#624 voice-page-modularity`: sign-in's and pairing's listeners mount in the page's order, a submitted form doing nothing and a second link offered, and come down again", () => {
  const { mountSignInControls } = VIEW_SETTINGS;
  const log = [];
  const nodes = {};
  const target = (id) => (nodes[id] ||= { id, listeners: [],
    addEventListener(type, listener) { this.listeners.push({ type, listener }); log.push(`listen ${id} ${type}`); },
    removeEventListener(type, listener) { this.listeners = this.listeners.filter((one) => one.type !== type || one.listener !== listener); } });
  const fire = (id, type, event = {}) => nodes[id].listeners.filter((one) => one.type === type).map((one) => one.listener(event));
  const act = (name) => (...args) => { log.push(`${name}${args.length ? ` ${args.join(" ")}` : ""}`); return name; };
  const codes = ["CODE-2", null];
  const was = globalThis.window;
  globalThis.window = target("window");
  try {
    const controls = mountSignInControls({
      lookup: (id) => target(id),
      saveToken: act("save"), forgetToken: act("forget"), redeemPairingInput: act("redeem input"), redeemPairing: act("redeem"),
      declinePairing: act("decline"), takePairingCode: () => { log.push("take code"); return codes.shift(); }, pairingOpened: act("offer"),
    });
    assert.deepStrictEqual(log, ["listen signin-form submit", "listen save-token click", "listen forget-token click", "listen pair-submit click",
      "listen pair-confirm click", "listen pair-dismiss click", "listen window hashchange"], "a listener was added out of the page's order");
    log.length = 0;
    let prevented = 0;
    fire("signin-form", "submit", { preventDefault: () => { prevented += 1; } });
    assert.equal(prevented, 1, "a submitted form was let through");
    assert.deepStrictEqual(["save-token", "forget-token", "pair-submit", "pair-confirm", "pair-dismiss"].flatMap((id) => fire(id, "click")),
      ["save", "forget", "redeem input", "redeem", "decline"], "what an act answers did not reach the dispatcher");
    // A link with a code is offered; a fragment change without one offers nothing.
    fire("window", "hashchange");
    fire("window", "hashchange");
    assert.deepStrictEqual(log, ["save", "forget", "redeem input", "redeem", "decline", "take code", "offer CODE-2", "take code"]);
    controls.unmount();
    assert.ok(Object.values(nodes).every((one) => one.listeners.length === 0), "a listener outlived unmount");
  } finally {
    globalThis.window = was;
  }
});

test("`#624 voice-page-modularity`: the reading preferences' switches reach what each names in the page's order, Enter sends read as the switch now says, and come down again", () => {
  const { mountPreferenceSwitches } = VIEW_SETTINGS;
  const log = [];
  const nodes = {};
  const target = (id) => (nodes[id] ||= { id, checked: false, listeners: [],
    addEventListener(type, listener) { this.listeners.push({ type, listener }); log.push(`listen ${id} ${type}`); },
    removeEventListener(type, listener) { this.listeners = this.listeners.filter((one) => one.type !== type || one.listener !== listener); } });
  const fire = (id, type) => nodes[id].listeners.filter((one) => one.type === type).map((one) => one.listener({ type }));
  const act = (name) => (...args) => { log.push(`${name}${args.length ? ` ${args.join(" ")}` : ""}`); return name; };
  const switches = mountPreferenceSwitches({
    lookup: (id) => target(id),
    toggleSpeedPopover: act("pace"), applyOwnRead: act("own apply"), undoOwnRead: act("own undo"), markOwnReadChanged: act("own"),
    hideEmptyChanged: act("empty"), showSystemChanged: act("system"), combineChanged: act("combine"), richHeadersChanged: act("headers"), inAppLinksChanged: act("links"),
    openInViewChanged: act("open in view"), afterDoneChanged: act("after done"), summariesChanged: act("summaries"), enterSendsChanged: act("enter sends"),
    markReadChanged: act("mark"), markReadQuoteGuardChanged: act("mark size"), markReadFoldGuardChanged: act("mark fold"),
    markReadNonquoteChanged: act("mark plain"), markReadFinalGuardChanged: act("mark final"), markReadFirstGuardChanged: act("mark first"),
  });
  const order = [["read-speed", "click"], ["own-read-apply", "click"], ["own-read-undo", "click"], ["mark-own-read", "change"],
    ["hide-empty-messages", "change"], ["show-system-messages", "change"], ["combine-messages", "change"], ["rich-headers", "change"], ["in-app-links", "change"],
    ["open-in-view", "change"], ["after-done", "change"], ["summarize-collapsed", "change"], ["enter-sends", "change"],
    ["mark-read-on-reply", "change"], ["mark-read-quote-guard", "change"], ["mark-read-fold-guard", "change"],
    ["mark-read-nonquote", "change"], ["mark-read-final-guard", "change"], ["mark-read-first-guard", "change"]];
  assert.deepStrictEqual(log, order.map(([id, type]) => `listen ${id} ${type}`), "a switch was heard out of the page's order");
  log.length = 0;
  nodes["enter-sends"].checked = true;
  assert.deepStrictEqual(order.flatMap(([id, type]) => fire(id, type)),
    ["pace", "own apply", "own undo", "own", "empty", "system", "combine", "headers", "links", "open in view", "after done", "summaries", "enter sends",
     "mark", "mark size", "mark fold", "mark plain", "mark final", "mark first"]);
  assert.deepStrictEqual(log, ["pace", "own apply", "own undo", "own", "empty", "system", "combine", "headers", "links", "open in view", "after done", "summaries",
    "enter sends true", "mark", "mark size", "mark fold", "mark plain", "mark final", "mark first"], "an act was handed the event, or Enter sends not read as the switch says");
  switches.unmount();
  assert.ok(Object.values(nodes).every((one) => one.listeners.length === 0), "a listener outlived unmount");
});

test("`#624 voice-page-modularity`: Help is closed, opened at its top, and opened at each topic's entry, in the page's order, and comes down again", () => {
  const { mountHelpLinks } = VIEW_SETTINGS;
  const log = [];
  const nodes = {};
  const target = (id) => (nodes[id] ||= { id, listeners: [],
    addEventListener(type, listener) { this.listeners.push({ type, listener }); log.push(`listen ${id}`); },
    removeEventListener(type, listener) { this.listeners = this.listeners.filter((one) => one.type !== type || one.listener !== listener); } });
  const links = mountHelpLinks({ lookup: (id) => target(id), closeHelp: (...args) => log.push(`close ${args.length}`), showHelp: (topic) => log.push(`show ${topic}`) });
  const topics = log.filter((line) => line.startsWith("listen help-link-")).map((line) => line.slice("listen help-link-".length));
  assert.ok(topics.length > 0, "no topic's ? was heard");
  assert.deepStrictEqual(log, ["listen close-help", "listen open-help", ...topics.map((topic) => `listen help-link-${topic}`)]);
  log.length = 0;
  for (const id of ["close-help", "open-help", `help-link-${topics[0]}`]) nodes[id].listeners.forEach((one) => one.listener({ type: "click" }));
  assert.deepStrictEqual(log, ["close 0", "show null", `show ${topics[0]}`]);
  links.unmount();
  assert.ok(Object.values(nodes).every((one) => one.listeners.length === 0), "a listener outlived unmount");
});

test("`#624 voice-page-modularity`: the channel box's listeners are mounted in the page's order, each answering its own act, then all come down", () => {
  const { mountChannelBoxListeners } = VIEW_SETTINGS;
  const log = [];
  const nodes = {};
  const target = (id) => (nodes[id] ||= { id, listeners: [],
    addEventListener(type, listener) { this.listeners.push({ type, listener }); log.push(`listen ${id} ${type}`); },
    removeEventListener(type, listener) { this.listeners = this.listeners.filter((one) => one.type !== type || one.listener !== listener); } });
  const fire = (id, type, event = { type }) => nodes[id].listeners.filter((one) => one.type === type).map((one) => one.listener(event));
  const act = (name) => (...args) => { log.push(`${name} ${args.length}`); return name; };
  let levelChosen = false;
  // The one document listener: a pointer anywhere, so a click elsewhere counts as leaving.
  globalThis.document = target("document");
  const box = mountChannelBoxListeners({
    lookup: (id) => target(id),
    selectChannel: act("select"), changeSelectedChannel: act("change channel"), channelPicked: act("picked"),
    choosePickerLevel: () => { log.push("picker level 0"); return levelChosen; }, resetPickerLevel: act("reset level"), notePickerKey: act("picker key"), notePickerPointer: act("picker pointer"),
    chooseSettingsService: act("service"), changeSettingsChannel: act("settings channel"),
    renderClearChoice: act("clear choice"), saveClear: act("save clear"), renderHistoryChoice: act("history choice"),
    saveHistory: act("save history"), prioritizeHistory: act("prioritize"), pushClear: act("push clear"),
    openRename: act("open rename"), cancelRename: act("cancel rename"), openAddChannel: act("open add"),
    cancelAddChannel: act("cancel add"), addChannel: act("add"), openBrowse: act("open browse"),
    closeBrowse: act("close browse"), scheduleDirectorySearch: act("schedule search"), directorySearchKey: act("search key"),
    directoryMore: act("more"), directoryRetry: act("retry"), hideChannel: act("hide"), removeChannel: act("remove"), saveAlias: act("save alias"),
    clearAlias: act("clear alias"), addNoiseRule: act("add noise"), noiseRuleKey: act("noise key"),
    saveSendSetting: act("ask before send"), renderPrompt: act("prompt"), saveInstructions: act("save instructions"),
    saveSystemPrompt: act("save system"), restoreSystemPrompt: act("restore system"), renderPrefix: act("prefix"),
    savePrefix: act("save prefix"), resetPrefix: act("reset prefix"), cacheRetry: act("cache retry"),
    askErase: act("ask erase"), answerEraseYes: act("erase yes"), answerEraseNo: act("erase no"),
  });
  assert.deepStrictEqual(log, ["listen discord-channel change", "listen discord-channel blur", "listen discord-channel keydown", "listen document pointerdown",
    "listen settings-service change", "listen settings-channel change", "listen upstream-clear-mode change",
    "listen upstream-clear-save click", "listen channel-history-mode change", "listen channel-history-save click",
    "listen channel-history-prioritize click", "listen upstream-clear-push click", "listen rename-channel click",
    "listen cancel-rename click", "listen open-add-channel click", "listen cancel-add-channel click",
    "listen add-channel click", "listen open-browse-channels click", "listen close-browse-channels click",
    "listen channel-directory-search input", "listen channel-directory-search keydown", "listen channel-directory-more click",
    "listen channel-directory-retry click", "listen hide-channel click", "listen remove-channel click", "listen save-alias click",
    "listen add-noise-rule click", "listen voice-ask-before-send change", "listen voice-instructions input",
    "listen voice-system-prompt input", "listen save-voice-instructions click", "listen save-voice-system-prompt click",
    "listen restore-voice-system-prompt click", "listen voice-post-prefix input", "listen save-voice-post-prefix click",
    "listen reset-voice-post-prefix click", "listen message-cache-retry click", "listen message-cache-erase click",
    "listen message-cache-confirm-yes click", "listen message-cache-confirm-no click", "listen noise-rule-new keydown",
    "listen clear-alias click"], "mounted out of the page's order");
  log.length = 0;
  fire("discord-channel", "change"); fire("settings-channel", "change"); fire("rename-channel", "click");
  fire("channel-directory-search", "keydown", { key: "Enter" }); fire("noise-rule-new", "keydown", { key: "Enter" });
  fire("voice-instructions", "input"); fire("clear-alias", "click");
  assert.deepStrictEqual(log, ["picker level 0", "select 0", "change channel 0", "picked 0", "settings channel 0", "open rename 0",
    "search key 1", "noise key 1", "prompt 0", "clear alias 0"]);
  // `#3418`: the picker's Hidden entry chooses no channel, and leaving the picker settles it.
  log.length = 0;
  levelChosen = true;
  fire("discord-channel", "change");
  fire("discord-channel", "blur");
  fire("discord-channel", "keydown", { key: "Escape" });
  fire("discord-channel", "keydown", { key: "ArrowDown" });
  fire("document", "pointerdown");
  fire("hide-channel", "click");
  assert.deepStrictEqual(log, ["picker level 0", "reset level 0", "reset level 1", "picker key 1", "picker pointer 0", "hide 0"]);
  box.unmount();
  delete globalThis.document;
  assert.ok(Object.values(nodes).every((one) => one.listeners.length === 0), "a listener outlived unmount");
});

/**
 * Client-config over Proxy owners that log every act. `flipAt` makes
 * the act of that name move the credential generation as it runs, which
 * is a capture inside the apply noticing another tab's replacement and
 * forgetting nested there (`#3469`); `stands` is the capture the page
 * would hand in.
 */
function clientConfigHarness(flipAt = null, { summarize = false } = {}) {
  const { createClientConfig } = VIEW_SETTINGS;
  const log = [];
  let generation = 0;
  const act = (name) => (...args) => {
    const entry = `${name}:${args.map(String).join(",")}`;
    log.push(entry);
    // A name, or one exact entry where an act runs twice (`fill` does,
    // and only the second fill proves the check behind the second one).
    if (name === flipAt || entry === flipAt) generation += 1;
  };
  const owner = (name, extra = {}) => new Proxy(extra, { get: (t, k) => (k in t ? t[k] : act(`${name}.${String(k)}`)), set: (t, k, v) => { log.push(`${name}.${String(k)}=${String(v && v.playback || v)}`); return true; } });
  const readAloud = owner("read", { storedWitVoice: () => "wit-1", storedReadAudioSource: () => "", readSpeed: 1 });
  const clientConfig = createClientConfig({
    noteSystemMessagesSupported: act("noteSystem"),
    el: (id) => ({ set textContent(v) { log.push(`el ${id}=${v}`); } }),
    holdingReader: (mutate) => mutate(),
    windowStorage: () => ({ getItem: () => null, setItem: () => {}, removeItem: () => {} }),
    setTitle: act("title"), readAloud: () => readAloud,
    providerFacts: owner("facts"), channelDirectory: owner("directory", { providerName: () => "Slack", channels: () => [] }),
    serverFacts: owner("server"), whoIsWho: owner("who"),
    learnProviders: act("learnProviders"), noteSelfAuthor: act("selfAuthor"),
    voiceProvider: owner("voiceProvider", { current: () => ({ name: "Agent" }) }),
    voiceCall: () => owner("call", { session: {} }),
    settingsReadouts: owner("readouts"),
    channelSettings: owner("channelSettings"),
    fillChannelSelect: act("fill"), restoreChannelComposer: act("restoreComposer"),
    summaryRows: owner("summaries", { disabledByServer: () => "", mode: () => false }),
    healthBanner: owner("healthBanner"),
    setSummaryMode: act("summaryMode"), storedSummarizeCollapsed: () => summarize,
    renderScrollTools: act("scrollTools"), applyChannelProvider: act("applyProvider"),
    upstreamClearBox: owner("upstream"), callResume: owner("resume"),
    voiceTranscript: () => ({}),
    speechHoldFrom: (h) => h, renderResumeState: act("resumeState"),
    noiseSettings: owner("noise"), agentSettings: owner("agentSettings"), agentPrefix: owner("prefix"),
    serverCacheBox: owner("cache"), seedServerThreadHues: act("hues"),
    selectedChannelId: () => "C1", startChannelStream: act("stream"),
    settingsSync: () => owner("sync"), messageCache: owner("messageCache"),
    uiState: { chosenViewsNow: () => [], forgetChosen: act("forgetChosen") },
    saveUiState: act("saveUi"), keyHints: owner("hints"),
  });
  return { clientConfig, log, stands: () => generation === 0 };
}

test("`#624 voice-page-modularity`: client-config puts its facts and settings into force in the page's order", () => {
  const { clientConfig, log } = clientConfigHarness();
  clientConfig.apply({ threading_supported: true, channels: [{ id: "C1" }], client_settings_supported: true });
  assert.ok(log.indexOf("facts.setThreading:true") < log.indexOf("directory.setChannels:[object Object]"), "threading settled after channels");
  assert.ok(log.indexOf("fill:discord-channel") < log.indexOf("channelSettings.renderChannelBox:undefined") || log.includes("channelSettings.renderChannelBox:"), "pickers filled before the box");
  assert.ok(log.indexOf("stream:C1") < log.indexOf("server.markConfigApplied:") && log.indexOf("server.markConfigApplied:") < log.indexOf("messageCache.saveCacheShell:[object Object]"), "config not marked applied after the stream, before the cache shell");
});

test("`#3469`: a forget inside the client-config apply stops it before the mark and the shell", () => {
  const config = { threading_supported: true, channels: [{ id: "C1" }], client_settings_supported: true };
  // Whole, first, so the negatives below can't pass against a harness
  // where nothing captured. The summary setting says collapsed, or
  // the summary mode never runs and a check before it can't be judged.
  const whole = clientConfigHarness(null, { summarize: true });
  assert.equal(whole.clientConfig.apply(config, whole.stands), true);
  for (const act of ["read.loadWitVoices:", "noteSystem:false", "fill:discord-channel",
    "fill:settings-channel", "channelSettings.renderAddChannelForm:",
    "channelSettings.renderChannelBox:", "restoreComposer:", "summaryMode:true",
    "scrollTools:", "upstream.render:", "cache.apply:undefined", "hues:C1", "stream:C1",
    "server.markConfigApplied:", "messageCache.saveCacheShell:[object Object]"]) {
    assert.ok(whole.log.includes(act), `fixture: ${act} never ran`);
  }
  // Each capture in the synchronous stretch, moved in turn, with the
  // acts that must not follow it. The stretch behind the picker fill
  // is the point (`#3469` delta): filling the reading picker captures
  // through Documents, and the box's three reads, the composer
  // restore and the summary mode all used to run behind that forget,
  // because the later check only stopped the stream and the mark.
  // Marking the config applied is what told recovery no proof was
  // owed, and the shell is fingerprinted with the token held by then,
  // so neither may follow any of these — the stream's own flip
  // included, where the stream is already started and only those two
  // acts are left to stop, which is why its own list is empty.
  const tail = ["scrollTools:", "upstream.render:", "cache.apply:", "hues:", "stream:"];
  const cases = [
    ["read.loadWitVoices", ["fill:", "summaryMode:", ...tail]],
    ["noteSystem", ["fill:", "summaryMode:", ...tail]],
    ["fill:discord-channel", ["fill:settings-channel", "channelSettings.renderChannelBox:",
      "restoreComposer:", "summaryMode:", ...tail]],
    ["fill:settings-channel", ["channelSettings.renderAddChannelForm:",
      "channelSettings.renderChannelBox:", "restoreComposer:", "summaryMode:", ...tail]],
    ["channelSettings.renderChannelBox", ["restoreComposer:", "summaryMode:", ...tail]],
    ["restoreComposer", ["summaryMode:", ...tail]],
    ["summaryMode", tail],
    ["scrollTools", ["upstream.render:", "cache.apply:", "hues:", "stream:"]],
    // The cache box redraws the history box, which reads: it's the
    // read behind the second upstream render, not decoration.
    ["upstream.render", ["cache.apply:", "hues:", "stream:"]],
    ["hues", ["stream:"]],
    ["stream", []],
  ];
  for (const [flipAt, stopped] of cases) {
    const h = clientConfigHarness(flipAt, { summarize: true });
    assert.equal(h.clientConfig.apply(config, h.stands), false, `${flipAt}: the apply said it finished`);
    assert.ok(h.log.some((one) => one === flipAt || one.startsWith(`${flipAt}:`)),
      `fixture: ${flipAt} never ran`);
    for (const act of stopped) {
      assert.deepStrictEqual(h.log.filter((one) => one.startsWith(act)), [],
        `${flipAt}: ${act} ran behind a forget, under a token this config never proved`);
    }
    assert.deepStrictEqual(h.log.filter((one) =>
      one.startsWith("server.markConfigApplied") || one.startsWith("messageCache.saveCacheShell")), [],
      `${flipAt}: the old config was marked applied, or its shell saved, for the replacement`);
  }
});

test("`#2722 vibe-talk-summaries-health-live-push`: one warning applier raises and clears the banner", () => {
  const { createClientConfig, createHealthBanner } = VIEW_SETTINGS;
  const els = {};
  // `#2831 vibe-talk-summarizer-health-banner-jump`: each hold records whether
  // the banner stood hidden as the hold began, so a show, a hide, and a
  // render that holds nothing are told apart.
  const holds = [];
  const el = (id) => (els[id] ||= {
    textContent: "", hidden: true, children: [], listeners: {},
    addEventListener(kind, fn) { this.listeners[kind] = fn; },
    click() { this.listeners.click?.(); },
    ownerDocument: {
      createElement: () => ({ className: "", textContent: "", title: "" }),
    },
    replaceChildren(...nodes) {
      this.children = nodes;
      this.textContent = nodes.map((n) => n.textContent).join("");
    },
  });
  const holdingReader = (mutate) => {
    holds.push(els["summarizer-health-banner"].hidden);
    mutate();
  };
  // `#2720`: the banner's owner, with its dismissal kept in a local cell.
  let dismissed = null;
  const healthBanner = createHealthBanner({
    el,
    holdingReader,
    dismissed: () => dismissed,
    storeDismissal: (identity) => { dismissed = identity; },
    clearDismissal: () => { dismissed = null; },
  });
  const clientConfig = createClientConfig({
    el,
    holdingReader,
    healthBanner,
  });
  clientConfig.applySummarizerWarning("summaries degraded for message: primary failed: boom");
  assert.deepEqual(holds, [true], "showing the banner took no reader hold");
  assert.equal(els["summarizer-health-banner"].hidden, false);
  // `#2831`: the same standing again while visible (every reattach and
  // re-read does this) writes nothing and holds nothing.
  clientConfig.applySummarizerWarning("summaries degraded for message: primary failed: boom");
  assert.deepEqual(holds, [true], "an unchanged re-push while visible took a reader hold");
  // Liaison 1706 (R5): the open banner is one short line; the full reason is behind it.
  assert.equal(els["summarizer-health-detail"].textContent, "Summaries may be incomplete");
  assert.equal(els["summarizer-health-full"].hidden, false);
  assert.equal(
    els["summarizer-health-full-text"].textContent,
    "summaries degraded for message: primary failed: boom",
  );
  clientConfig.applySummarizerWarning("");
  assert.deepEqual(holds, [true, false], "hiding the banner took no reader hold");
  assert.equal(els["summarizer-health-banner"].hidden, true, "a cleared warning left the banner up");
  assert.equal(els["summarizer-health-detail"].textContent, "");
  // `#2831`: the same standing again writes nothing and holds nothing, and a
  // render that leaves the hidden banner hidden holds nothing either.
  clientConfig.applySummarizerWarning("");
  clientConfig.applyPostingIdentity({ username: "fixture-owner", standing: "owner" });
  assert.deepEqual(holds, [true, false], "a render that changed nothing on screen took a reader hold");
  // `#2723` posting half: not the owner names the username on banner and Settings.
  clientConfig.applyPostingIdentity({ username: "fixture-bot", standing: "other" });
  assert.equal(els["summarizer-health-banner"].hidden, false);
  assert.equal(els["summarizer-health-detail"].textContent, "Posting as fixture-bot, not you");
  assert.equal(
    els["summarizer-health-full-text"].textContent,
    "Messages you send now go out under fixture-bot",
  );
  // Both standings at once sit inline on the banner's one line, never wrap mid-standing.
  clientConfig.applySummarizerWarning("summaries degraded for message: primary failed: boom");
  assert.deepEqual(
    els["summarizer-health-detail"].children.map((c) => [c.className, c.textContent, c.title]),
    [
      ["health-line", "Summaries may be incomplete", "Summaries may be incomplete"],
      ["health-line", "Posting as fixture-bot, not you", "Posting as fixture-bot, not you"],
    ],
  );
  assert.equal(els["posting-as"].hidden, false);
  assert.equal(els["posting-as"].textContent, "Posting as fixture-bot, not you");
  // A decided block names itself on the chip; a serving degradation does not.
  clientConfig.applySummarizerWarning(
    "summaries blocked: the AI gateway requires an agent identity for this request",
  );
  assert.deepEqual(
    els["summarizer-health-detail"].children.map((c) => c.textContent),
    ["Summaries blocked", "Posting as fixture-bot, not you"],
  );
  // Unconfigured summaries show a clear off state rather than silently hiding.
  clientConfig.applySummarizerWarning(
    "Summaries are off: no model configured for thread summaries and Discuss (configure [summaries.llm])",
  );
  assert.deepEqual(
    els["summarizer-health-detail"].children.map((c) => c.textContent),
    ["Summaries are off: no model configured", "Posting as fixture-bot, not you"],
  );
  // All failover backends exhausted surfaces a clear paused state.
  clientConfig.applySummarizerWarning(
    "Summaries paused: all configured summarizer backends are out of tokens/quota (next reset in 10m)",
  );
  assert.deepEqual(
    els["summarizer-health-detail"].children.map((c) => c.textContent),
    ["Summaries paused: all backends out of tokens", "Posting as fixture-bot, not you"],
  );
  clientConfig.applySummarizerWarning("");
  clientConfig.applyPostingIdentity({ username: "fixture-owner", standing: "owner" });
  assert.equal(els["summarizer-health-banner"].hidden, true, "posting as the owner raised a banner");
  assert.equal(els["posting-as"].textContent, "Posting as you");
  clientConfig.applyPostingIdentity({ username: "fixture-bot", standing: "expected" });
  assert.equal(els["summarizer-health-banner"].hidden, true, "an expected bot raised a banner");
  assert.equal(els["posting-as"].textContent, "Posting as fixture-bot");
  // The dismiss X hides the failure it was dismissed under (`#2720` synced
  // identity; `#2984` compact line): the same trouble re-applied stays hidden
  // with the marker standing in its place, and a different trouble shows again.
  clientConfig.applySummarizerWarning(
    "summaries blocked: the AI gateway requires an agent identity for this request",
  );
  assert.equal(els["summarizer-health-banner"].hidden, false, "the blocked standing did not show");
  els["summarizer-health-dismiss"].click();
  assert.equal(els["summarizer-health-banner"].hidden, true, "the dismiss X left the banner up");
  assert.equal(els["summarizer-health-marker"].hidden, false, "dismissing left no marker to reopen with");
  clientConfig.applySummarizerWarning(
    "summaries blocked: the AI gateway requires an agent identity for this request",
  );
  assert.equal(els["summarizer-health-banner"].hidden, true, "the dismissed trouble came back");
  clientConfig.applySummarizerWarning("summaries degraded for message: primary failed: boom");
  assert.equal(els["summarizer-health-banner"].hidden, false, "a different trouble stayed dismissed");
  assert.equal(els["summarizer-health-detail"].textContent, "Summaries may be incomplete");
  // `#2831`: every show, hide, and visible-to-visible resize above ran inside
  // the hold (hidden at entry only for the shows: the first degraded, the
  // posting show, the blocked show, and the degraded show after its dismissal);
  // nothing else held.
  assert.deepEqual(holds, [true, false, true, false, false, false, false, false, false, true, false, true]);
  // `#2720`: the × dismisses the standing summaries failure (its class and kind
  // kept, not its words); the marker stands in its place and brings it back.
  // The posting line is not dismissible: with both standings up, dismissing
  // the summaries failure leaves the posting line standing and no marker.
  clientConfig.applySummarizerWarning("summaries degraded for message: primary failed: boom");
  clientConfig.applyPostingIdentity({ username: "fixture-bot", standing: "other" });
  assert.equal(els["summarizer-health-dismiss"].hidden, false, "no × on a standing summaries failure");
  els["summarizer-health-dismiss"].listeners.click();
  assert.notEqual(dismissed, null, "the × kept no dismissal");
  assert.equal(els["summarizer-health-banner"].hidden, false, "dismissing summaries hid the posting line too");
  assert.deepEqual(
    els["summarizer-health-detail"].children.map((c) => c.textContent),
    ["Posting as fixture-bot, not you"],
    "the dismissed summaries line still stands",
  );
  assert.equal(els["summarizer-health-marker"].hidden, true, "the marker stood beside a standing banner");
  assert.equal(els["summarizer-health-dismiss"].hidden, true, "the × stood with no summaries line to dismiss");
  // The same failure again does not re-open it; a healthy refresh clears the
  // dismissal, so the failure recurring after recovery shows once more.
  clientConfig.applySummarizerWarning("summaries degraded for message: primary failed: boom");
  assert.equal(els["summarizer-health-detail"].children.length, 1, "the same failure re-opened the banner");
  clientConfig.applySummarizerWarning("");
  assert.equal(dismissed, null, "a healthy refresh kept the dismissal");
  clientConfig.applySummarizerWarning("summaries degraded for message: primary failed: boom");
  assert.equal(els["summarizer-health-detail"].children.length, 2, "a recovered-then-recurred failure stayed down");
  // With no posting line, the marker stands in the banner's slot and re-opens it.
  clientConfig.applyPostingIdentity({ username: "fixture-owner", standing: "owner" });
  els["summarizer-health-dismiss"].listeners.click();
  assert.equal(els["summarizer-health-banner"].hidden, true, "the banner stood after its ×");
  assert.equal(els["summarizer-health-marker"].hidden, false, "no marker stood for the dismissed failure");
  els["summarizer-health-marker"].listeners.click();
  assert.equal(dismissed, null, "the marker kept the dismissal it re-opened");
  assert.equal(els["summarizer-health-banner"].hidden, false, "the marker did not bring the banner back");
  assert.equal(els["summarizer-health-marker"].hidden, true, "the marker stood beside its banner");
});

test("`#2856 visible-vibe-talk-versions`: the Server line names the version client-config said, and nothing when it said none", () => {
  const { mountSettingsReadouts } = VIEW_SETTINGS;
  const els = {};
  const readouts = mountSettingsReadouts({
    lookup: (id) => (els[id] ||= { textContent: "", title: "" }),
    deploymentHost: () => "example.test:8443",
    pageOutOfDate: () => false,
    pageBuild: "",
    serverPageBuild: "",
    voice: { name: "Agent", settings_url: null, instance_id: null },
    renderFolds: () => {},
    deviceSettings: () => ({}),
  });
  readouts.serverVersion("0.2.0");
  assert.equal(els["settings-server-version"].textContent, "vibe-talk 0.2.0");
  assert.equal(els["settings-server-version"].title, "vibe-talk 0.2.0");
  // A newer server's version replaces it word for word, trimmed.
  readouts.serverVersion(" 0.3.1 ");
  assert.equal(els["settings-server-version"].textContent, "vibe-talk 0.3.1");
  // An older server that sends no version is never reported as one.
  for (const none of [undefined, null, "", "   ", 7]) {
    readouts.serverVersion(none);
    assert.equal(els["settings-server-version"].textContent, "", `version ${String(none)} drew a line`);
    assert.equal(els["settings-server-version"].title, "");
  }
});

test("`#2856 visible-vibe-talk-versions`: the changelog's newest released version is the crate version", () => {
  const cargo = readFileSync(new URL("../../../Cargo.toml", import.meta.url), "utf8");
  const version = /^version = "([^"]+)"/m.exec(cargo)[1];
  const changelog = readFileSync(new URL("../../../CHANGELOG.md", import.meta.url), "utf8");
  const released = /^## (\d+\.\d+\.\d+) — /m.exec(changelog)[1];
  assert.equal(released, version, "CHANGELOG.md and Cargo.toml name different versions; bump both together");
});

test("`#624 voice-page-modularity`: sign-in shows the main screen on a network failure and sign-in on a refusal", async () => {
  const { createSignIn, SAVE_LABEL } = VIEW_SETTINGS;
  assert.equal(SAVE_LABEL, "Save token");
  const make = (config) => {
    const log = [];
    const sign = createSignIn({
      el: () => ({ set textContent(v) { log.push(`state:${v}`); } }),
      field: () => ({ value: "" }), token: () => "tok", signedOutByRename: () => false,
      config, applyClientConfig: () => log.push("config"),
      forgetMessages: () => log.push("forget"), showError: (t) => log.push(`error:${t}`),
      setStatus: (t) => log.push(`status:${t}`), refusalSentence: (e) => `refused:${e.message}`,
      showScreen: (n) => log.push(`screen:${n}`), loadFreshAt: () => null,
      setChannelFreshness: (s) => log.push(`fresh:${s}`), payReopenRead: () => { log.push("reopen-read"); return true; }, schedulePoll: () => log.push("poll"),
      channelContextKey: () => "k", threading: () => false,
      reconcileChannelSnapshot: () => log.push("reconcile"), clearError: () => {},
      reopenSavedView: () => log.push("reopen"), setState: (s) => log.push(`set:${s}`),
      voiceTranscript: () => ({ loadStoredConversation: () => log.push("stored") }),
      startSettingsSync: () => log.push("sync"), settleUnconfirmedSends: () => log.push("settle"),
      credentialStore: () => ({ keep() {}, forget() {} }), stopOutgoingSends: () => {},
      markSave: () => {}, revertSaveLater: () => {},
      settingsSync: () => ({ forget() {} }),
      deepLinks: { signOut() {}, noteWritten() {} }, clearLinkedMark() {}, forgetLinkJumps() {},
      backHistory: () => null, location: () => null, stopChannelStream: () => {},
    });
    return { sign, log };
  };
  const refused = make(() => Promise.reject(Object.assign(new Error("no"), { refused: true, status: 401 })));
  assert.equal(await refused.sign.signIn(), false);
  // `#3469` review: the central forget ran before this error reached sign-in,
  // and a scoped refusal keeps the rows, so sign-in itself forgets nothing.
  assert.ok(refused.log.includes("screen:signin") && !refused.log.includes("forget"), "a refusal kept the main screen");
  const down = make(() => Promise.reject(Object.assign(new Error("down"), { network: true })));
  assert.equal(await down.sign.signIn(), true);
  assert.ok(down.log.includes("screen:main") && down.log.includes("reopen-read"), "a network failure bounced to sign-in");
});

/**
 * Sign-in over a held client-config wire and a generation the test can
 * move. `hooks` stand in for single acts of the tail (`#3469`), each
 * handed the harness so it can move the generation as a capture inside
 * it would; `keep` is the store's own.
 */
function heldSignIn(hooks = {}) {
  const { createSignIn } = VIEW_SETTINGS;
  const log = [];
  const wire = [];
  const field = { value: "" };
  let token = "A";
  let generation = 0;
  const h = { log, wire, field, move: () => { generation += 1; } };
  const act = (name, run) => (...args) => (hooks[name] ? hooks[name](h, ...args) : run(...args));
  const sign = createSignIn({
    el: () => ({ set textContent(v) { log.push(`state:${v}`); } }),
    field: () => field, token: () => token, signedOutByRename: () => false,
    config: () => new Promise((resolve, reject) => wire.push({ token, resolve, reject })),
    applyClientConfig: act("config", () => { log.push("config"); return true; }),
    forgetMessages: () => { generation += 1; log.push("forget"); },
    adoptCredential: (expected) => log.push(`adopt:${expected}`),
    claimScreen: () => log.push("claim"),
    captureCredential: () => { const mine = generation; return () => mine === generation; },
    recoverStandingPanes: act("panes", () => log.push("panes")),
    retrySignInLater: () => log.push("retry"),
    showError: (t) => log.push(`error:${t}`),
    setStatus: (t) => log.push(`status:${t}`), refusalSentence: (e) => `refused:${e.message}`,
    showScreen: (n) => log.push(`screen:${n}`), loadFreshAt: () => null,
    setChannelFreshness: (s) => log.push(`fresh:${s}`),
    payReopenRead: act("reopenRead", () => { log.push("reopen-read"); return false; }),
    schedulePoll: () => log.push("poll"),
    channelContextKey: () => "k", threading: () => false,
    reconcileChannelSnapshot: act("reconcile", () => log.push("reconcile")), clearError: () => {},
    reopenSavedView: act("reopen", () => log.push("reopen")), setState: (s) => log.push(`set:${s}`),
    voiceTranscript: () => ({ loadStoredConversation: () => log.push("stored") }),
    startSettingsSync: act("sync", () => log.push("sync")),
    flushDraftSync: act("drafts", () => log.push("drafts")),
    settleUnconfirmedSends: act("settle", () => log.push("settle")),
    credentialStore: () => ({ keep: hooks.keep || ((value) => { token = value; }), forget: () => { token = ""; } }),
    stopOutgoingSends: () => {}, markSave: () => {}, revertSaveLater: () => {},
    settingsSync: () => ({ forget() {} }),
    deepLinks: { signOut() {}, noteWritten() {} }, clearLinkedMark() {}, forgetLinkJumps() {},
    backHistory: () => null, location: () => null, stopChannelStream: () => {},
  });
  return Object.assign(h, { sign });
}

test("`#3469` core review: sign-in's catch rechecks its credential, an invalid refusal keeps its words, and one proof runs at a time", async () => {
  // A forget queued between the client's last check and the catch. Neither
  // a transient failure nor a scoped refusal may show a screen, word a
  // status or arm anything for a credential nobody holds.
  for (const failure of [
    Object.assign(new Error("down"), { network: true }),
    Object.assign(new Error("scoped"), { refused: true, refusal: "scoped", status: 403 }),
  ]) {
    const h = heldSignIn();
    const proof = h.sign.signIn();
    h.move();
    h.wire[0].reject(failure);
    assert.equal(await proof, false);
    assert.deepStrictEqual(h.log, [], `a stale ${failure.message} still acted: ${h.log}`);
  }
  // The exception: refusing an invalid token is what moved the generation,
  // so its capture never stands in the catch, and the reader is still owed
  // the words saying why the page emptied.
  {
    const h = heldSignIn();
    const proof = h.sign.signIn();
    h.move();
    h.wire[0].reject(Object.assign(new Error("gone"), { refused: true, refusal: "invalid", status: 401 }));
    assert.equal(await proof, false);
    assert.deepStrictEqual(h.log,
      ["error:This server refused that token: gone", "status:refused:gone", "screen:signin"]);
  }
  // A transient failure that stands asks recovery to retry, beside the poll
  // the channel still wants for itself.
  {
    const h = heldSignIn();
    const proof = h.sign.signIn();
    h.wire[0].reject(Object.assign(new Error("down"), { network: true }));
    assert.equal(await proof, true);
    assert.deepStrictEqual(h.log.filter((one) => ["retry", "poll", "screen:main"].includes(one)),
      ["screen:main", "retry", "poll"]);
  }
  // One proof at a time while its credential stands: a poll and a recovery
  // timer arriving together read client-config once and apply it once.
  {
    const h = heldSignIn();
    const one = h.sign.signIn();
    const two = h.sign.signIn();
    assert.deepStrictEqual(h.wire.map((one) => one.token), ["A"], "two proofs went out together");
    h.wire[0].resolve({});
    assert.deepStrictEqual(await Promise.all([one, two]), [true, true]);
    assert.deepStrictEqual(h.log.filter((one) => one === "config"), ["config"]);
  }
  // But a Save that replaces the token mid-proof isn't handed the old
  // answer. The flight runs again for the replacement, and Save clears its
  // box on that proof rather than on a false nobody would follow up.
  {
    const h = heldSignIn();
    const old = h.sign.signIn();
    h.field.value = "B";
    const saving = h.sign.saveToken();
    assert.deepStrictEqual(h.wire.map((one) => one.token), ["A"],
      "the replacement's proof started beside the old one");
    h.wire[0].resolve({});
    await new Promise((resolve) => setImmediate(resolve));
    assert.deepStrictEqual(h.wire.map((one) => one.token), ["A", "B"],
      "nobody proved the replacement");
    h.wire[1].resolve({});
    assert.equal(await old, true, "the first caller didn't get the newest proof's answer");
    await saving;
    assert.equal(h.field.value, "", "Save kept a token the server took");
    assert.deepStrictEqual(h.log.filter((one) => one === "config" || one.startsWith("adopt:")),
      ["adopt:B", "config"], "the old config applied, or the new one didn't");
  }
});

test("`#3469`: sign-in's tail stands down wherever its credential goes, and a Save that doesn't stick says so", async () => {
  const tail = ["config", "reconcile", "screen:main", "reopen", "reopen-read",
    "status:Ready.", "set:idle", "stored", "sync", "drafts", "panes", "settle"];
  // Whole, first: a proof that stands reads, proves the settings sync,
  // flushes the drafts typed while it was on its way, and settles.
  {
    const h = heldSignIn();
    const proof = h.sign.signIn();
    h.wire[0].resolve({});
    assert.equal(await proof, true);
    assert.deepStrictEqual(h.log, tail);
  }
  // An apply that didn't finish is recovery's, whole: no reconcile, and
  // nothing behind it.
  {
    const h = heldSignIn({ config: (held) => { held.log.push("config"); held.move(); return false; } });
    const proof = h.sign.signIn();
    h.wire[0].resolve({});
    assert.equal(await proof, false);
    assert.deepStrictEqual(h.log, ["config"], "sign-in read on behind an apply that stood down");
  }
  // Each act of the tail can be the one whose capture notices the
  // replacement — the reconcile's draft offer first of all, which is
  // where the original bug survived the apply's own checks. Whatever
  // stands behind that act doesn't run, and the answer is false, so a
  // poll that signed in neither reads the side column nor re-arms the
  // poll the forget stopped.
  for (const [name, upTo] of [["reconcile", 2], ["reopen", 4], ["reopenRead", 5],
    ["sync", 9], ["drafts", 10], ["panes", 11], ["settle", 12]]) {
    const h = heldSignIn({ [name]: (held) => {
      held.log.push(tail[upTo - 1]);
      held.move();
      return false;
    } });
    const proof = h.sign.signIn();
    h.wire[0].resolve({});
    assert.equal(await proof, false, `${name}: sign-in answered true for a credential that went`);
    assert.deepStrictEqual(h.log, tail.slice(0, upTo),
      `${name}: sign-in carried on reading or proving for the replacement`);
  }
  // The transient failure's reopen read can notice it too, and the poll
  // behind it would undo the forget's stop.
  {
    const h = heldSignIn({ reopenRead: (held) => { held.log.push("reopen-read"); held.move(); return false; } });
    const proof = h.sign.signIn();
    h.wire[0].reject(Object.assign(new Error("down"), { network: true }));
    assert.equal(await proof, false);
    assert.ok(!h.log.includes("poll"), "a stale failure armed the poll behind the clear");
  }
  // A Save whose keep doesn't stick, however it fails. The forget has
  // already emptied the page, so the sign-in screen and the error are
  // what's owed — not an exception, and not a silent return over
  // nothing with the old token still in storage.
  for (const keep of [() => { throw new Error("QuotaExceededError"); }, () => {}]) {
    const h = heldSignIn({ keep });
    h.field.value = "B";
    await h.sign.saveToken();
    assert.deepStrictEqual(h.wire, [], "a token that wasn't saved was proved");
    assert.equal(h.log.at(-1), "screen:signin");
    assert.ok(h.log.includes("forget") &&
      h.log.includes("state:the earlier token is still saved in this browser") &&
      h.log.some((one) => one.includes("the token was NOT saved")) &&
      !h.log.some((one) => one.startsWith("adopt:")),
    `a failed Save didn't say where it stood: ${h.log}`);
    assert.equal(h.field.value, "B", "the reader's pasted token went with the failure");
  }
  // A keep that throws beside the token storage still holds is a save
  // that stands, which only the readback can tell.
  {
    const h = heldSignIn({ keep: () => { throw new Error("QuotaExceededError"); } });
    const saving = h.sign.saveToken();
    assert.deepStrictEqual(h.wire.map((one) => one.token), ["A"]);
    h.wire[0].resolve({});
    await saving;
    assert.ok(h.log.includes("adopt:A") && h.log.includes("screen:main"));
  }
});

test("`#3469` core review: recovery retries sign-in on its own timer until a config applies, and a hidden page doesn't read", async () => {
  const { createCredentialRecovery, CREDENTIAL_RECOVERY_RETRY_MS } = VIEW_SETTINGS;
  const flush = () => new Promise((resolve) => setImmediate(resolve));
  // No view anywhere in these dependencies, which is the point: the poll
  // died off-channel, and this timer can't tell Documents from Voice.
  const make = () => {
    const state = { token: "B", refused: false, applied: false, hidden: false, answers: [], calls: 0 };
    const timers = new Map();
    let next = 1;
    const recovery = createCredentialRecovery({
      token: () => state.token, refused: () => state.refused,
      configApplied: () => state.applied, hidden: () => state.hidden,
      signIn: () => { state.calls += 1; return state.answers.shift() ?? Promise.resolve(true); },
      setTimeout: (run, ms) => { const id = next++; timers.set(id, { run, ms }); return id; },
      clearTimeout: (id) => timers.delete(id),
    });
    const fire = async () => {
      const [id, timer] = [...timers][0] ?? [];
      assert.ok(timer, "no recovery timer was armed");
      timers.delete(id);
      timer.run();
      await flush();
      return timer.ms;
    };
    return { state, timers, recovery, fire, armed: () => [...timers.values()].map((one) => one.ms) };
  };

  // A replacement is proved at once, coalesced, and a server that didn't
  // answer gets another attempt each retry wait until its config applies.
  {
    const h = make();
    h.recovery.schedule();
    h.recovery.schedule();
    assert.deepStrictEqual(h.armed(), [0], "a storage event and the request behind it armed twice");
    assert.equal(await h.fire(), 0);
    assert.deepStrictEqual([h.state.calls, h.armed()], [1, [CREDENTIAL_RECOVERY_RETRY_MS]],
      "a transient failure wasn't retried on recovery's own timer");
    assert.equal(await h.fire(), CREDENTIAL_RECOVERY_RETRY_MS);
    assert.deepStrictEqual([h.state.calls, h.armed()], [2, [CREDENTIAL_RECOVERY_RETRY_MS]]);
    h.state.answers.push(Promise.resolve(true).then((one) => { h.state.applied = true; return one; }));
    await h.fire();
    assert.deepStrictEqual([h.state.calls, h.armed()], [3, []], "an applied config kept the retry going");
    h.recovery.retryLater();
    h.recovery.schedule();
    assert.deepStrictEqual(h.armed(), [], "a proved page armed another proof");
  }
  // A boot, a Save or a poll that failed outside an attempt gets the same
  // timer, and a newer replacement doesn't inherit its wait.
  {
    const h = make();
    h.recovery.retryLater();
    h.recovery.retryLater();
    assert.deepStrictEqual(h.armed(), [CREDENTIAL_RECOVERY_RETRY_MS]);
    h.recovery.schedule();
    assert.deepStrictEqual(h.armed(), [0], "the replacement waited out an older credential's retry");
  }
  // Refusals stop it: sign-in's false covers a scoped one the session doesn't
  // call refused, and a token refused outright or gone isn't asked about.
  for (const stop of ["scoped", "refused", "gone"]) {
    const h = make();
    if (stop === "scoped") h.state.answers.push(Promise.resolve(false));
    h.recovery.schedule();
    if (stop === "refused") h.state.refused = true;
    if (stop === "gone") h.state.token = "";
    await h.fire();
    assert.deepStrictEqual([h.state.calls, h.armed()], [stop === "scoped" ? 1 : 0, []],
      `recovery kept asking after ${stop}`);
  }
  // Hidden, it doesn't read at all: a replacement noticed in a pocket and a
  // retry that comes due there are both owed to the return, and a retry still
  // armed on return goes now rather than a further wait after it.
  {
    const h = make();
    h.state.hidden = true;
    h.recovery.schedule();
    assert.deepStrictEqual([h.state.calls, h.armed()], [0, []], "a hidden page read");
    h.state.hidden = false;
    h.recovery.onReturn();
    await flush();
    assert.deepStrictEqual([h.state.calls, h.armed()], [1, [CREDENTIAL_RECOVERY_RETRY_MS]],
      "the return didn't pay what was owed");
    h.state.hidden = true;
    await h.fire();
    assert.deepStrictEqual([h.state.calls, h.armed()], [1, []], "a retry read in a pocket");
    h.state.hidden = false;
    h.recovery.onReturn();
    await flush();
    assert.equal(h.state.calls, 2);
    assert.deepStrictEqual(h.armed(), [CREDENTIAL_RECOVERY_RETRY_MS]);
    h.recovery.onReturn();
    await flush();
    assert.equal(h.state.calls, 3, "an armed retry waited out the reader's return");
  }
  // A replacement arriving on the wire is proved next, not behind a retry,
  // and a sign-out leaves nothing armed or owed.
  {
    const h = make();
    let release;
    h.state.answers.push(new Promise((resolve) => { release = resolve; }));
    h.recovery.schedule();
    const [id, timer] = [...h.timers][0];
    h.timers.delete(id);
    timer.run();
    await flush();
    assert.equal(h.state.calls, 1);
    h.recovery.schedule();
    release(false);
    await flush();
    assert.deepStrictEqual([h.state.calls, h.armed()], [2, [CREDENTIAL_RECOVERY_RETRY_MS]],
      "the newer credential wasn't proved behind the old attempt");
    h.recovery.stop();
    assert.deepStrictEqual(h.armed(), []);
    h.recovery.onReturn();
    await flush();
    assert.equal(h.state.calls, 2, "a sign-out left a proof owed");
  }
});

test("`#624 voice-page-modularity`: the settings sync glue makes neither owner until first use, and starts only through its view", () => {
  const { createSettingsSyncGlue } = VIEW_SETTINGS;
  const log = [];
  const glue = createSettingsSyncGlue({
    createSync: (apply, status) => { log.push("make sync"); return { apply, status, refresh: () => Promise.resolve(), onFrame() {}, forget() {}, setSupported() {}, agreed: () => null }; },
    mountView: (sync) => { log.push("make view"); assert.equal(typeof sync, "function"); return { apply: (k) => log.push(`apply:${k}`), status: (t) => log.push(`status:${t}`), start: () => log.push("start") }; },
  });
  assert.deepStrictEqual(log, [], "an owner was made at construction");
  glue.applySyncedSetting("READ_MODE_KEY");
  glue.startSettingsSync();
  assert.deepStrictEqual(log, ["make view", "apply:READ_MODE_KEY", "start"], "the view was not made first, on first use");
  glue.settingsSync();
  glue.settingsSync();
  assert.deepStrictEqual(log.filter((line) => line === "make sync"), ["make sync"], "the reconciler was made twice");
});

test("`#624 voice-page-modularity`: Help's way in shows the screen, then opens the entry asked for; the stored screen values are the device's copies", () => {
  const { mountHelpScreen, createStoredScreen } = VIEW_SETTINGS;
  const log = [];
  const screen = mountHelpScreen({
    showScreen: (name) => log.push(`screen ${name}`),
    openAt: (slug) => log.push(`open ${slug}`),
  });
  screen.showHelp("keyboard");
  screen.showHelp(null);
  assert.deepStrictEqual(log, ["screen help", "open keyboard", "screen help", "open null"]);
  const stored = createStoredScreen({ msgScale: () => 125, readingWidth: () => 72 });
  assert.equal(stored.storedMsgScale(), 125);
  assert.equal(stored.storedReadingWidth(), 72);
});

test("`#1398 reading-width-handle-gate`: the handle shows only past the default reading width, and full width applies below it", () => {
  const { readingGripShown, effectiveReadingWidth, READING_GRIP_THRESHOLD_CH } = VIEW_SETTINGS;
  // The threshold is the default reading width (DEFAULT_READING_CH, 72ch): a column no
  // wider than the width a reader gets by default reads best at full width.
  assert.equal(READING_GRIP_THRESHOLD_CH, 72);
  // Fed measured widths: at 8px per character the threshold stands at 576px.
  assert.equal(readingGripShown(575, 8), false, "a column under the threshold still showed the handle");
  assert.equal(readingGripShown(576, 8), false, "a column exactly at the threshold showed the handle");
  assert.equal(readingGripShown(577, 8), true, "a column past the threshold hid the handle");
  // The same decision at a larger type size (10px per character, threshold 720px): a
  // squeezed 700px column hides it, a 900px one-column desk keeps it.
  assert.equal(readingGripShown(700, 10), false);
  assert.equal(readingGripShown(900, 10), true);
  // An unmeasured column (no layout yet, or a refused measurement) keeps the handle.
  assert.equal(readingGripShown(0, 8), true);
  assert.equal(readingGripShown(1200, 0), true);
  assert.equal(readingGripShown(Number.NaN, 8), true);
  // Hysteresis: below the threshold the handle hides from either state, above the
  // threshold plus its band it shows from either state, and inside the band (72–78ch,
  // 720–780px at 10px per character) it keeps the state it had — so a column resized
  // through the boundary does not flip the control on the way.
  const { readingGripVisibility, READING_GRIP_HYSTERESIS_CH } = VIEW_SETTINGS;
  assert.equal(READING_GRIP_HYSTERESIS_CH, 6);
  assert.equal(readingGripVisibility(true, 700, 10), false, "a clearly squeezed column kept the handle");
  assert.equal(readingGripVisibility(false, 700, 10), false);
  assert.equal(readingGripVisibility(false, 900, 10), true, "a clearly wide column did not earn the handle back");
  assert.equal(readingGripVisibility(true, 900, 10), true);
  assert.equal(readingGripVisibility(true, 750, 10), true, "a column in the band lost the handle it had");
  assert.equal(readingGripVisibility(false, 750, 10), false, "a column in the band gained a handle it had not earned");
  assert.equal(readingGripVisibility(true, 720, 10), true, "a column at the threshold flipped");
  assert.equal(readingGripVisibility(false, 780, 10), false, "a column at the band's top flipped");
  assert.equal(readingGripVisibility(false, 0, 10), false, "an unmeasured column changed state");
  assert.equal(readingGripVisibility(true, Number.NaN, 10), true, "an unmeasured column changed state");
  // Below the threshold the remembered narrower width is kept, not applied: the column
  // is applied at full width (the widest allowed, which cannot cap a column this size).
  assert.equal(effectiveReadingWidth(54, false), 120, "a squeezed column still applied the remembered width");
  assert.equal(effectiveReadingWidth(54, true), 54, "a wide column did not apply the remembered width");
  assert.equal(effectiveReadingWidth(120, false), 120);
});

test("`#1562 settings-long-message-share-inputs`: the first-share fields commit typed numbers clamped, restore the previous value when emptied, and grey out with the guard", () => {
  const { mountMessagePreferences } = VIEW_SETTINGS;
  const els = {};
  const el = (id) => (els[id] ||= { id, value: "", checked: false, disabled: false, hidden: false, textContent: "",
    attrs: new Map(), setAttribute(k, v) { this.attrs.set(k, String(v)); },
    removeAttribute(k) { this.attrs.delete(k); }, getAttribute(k) { return this.attrs.get(k) ?? null; } });
  const keptStore = new Map();
  const clamp = (v, lo, hi, dflt) => {
    const t = typeof v === "string" ? v.trim() : v;
    if (t === "" || t === null || t === undefined || !Number.isFinite(Number(t))) return dflt;
    return Math.min(hi, Math.max(lo, Math.round(Number(t))));
  };
  let prefs;
  prefs = mountMessagePreferences({
    lookup: el,
    deviceSettings: () => ({ keep: (s, n) => keptStore.set(s.key, n), keptAs: (s, n) => keptStore.get(s.key) === n }),
    status: () => {},
    persistCollapsedLines: () => true, changeCollapsedLines: (v) => v,
    persistCardMaxLines: () => true, changeCardMaxLines: (v) => v,
    applyQuoteReadPercent: (v) => clamp(v, 0, 100, 5),
    applyMarkReadOnReply: () => {}, applyMarkReadQuoteGuard: () => {}, applyMarkReadFoldGuard: () => {},
    applyMarkReadNonquote: () => {}, applyMarkReadFinalGuard: () => {}, applyMarkReadFirstGuard: () => {},
    applyMarkReadFirstPercent: (v) => { const n = clamp(v, 0, 100, 50); prefs.markRead.renderFirstPercent(n); return n; },
    applyMarkReadLongWords: (v) => { const n = clamp(v, 0, 5000, 0); prefs.markRead.renderLongWords(n); return n; },
    applyInAppLinks: () => {}, redrawMessageLinks: () => {}, applySummarizeCollapsed: () => {},
    applyRichHeaders: () => {}, applyMarkOwnRead: () => {}, applyHideEmptyMessages: () => {},
    redrawHiddenEmptyMessages: () => {}, applyCombineMessages: () => {}, regroupChannelRows: () => {},
    chooseOpenInView: () => {}, storedOpenInView: () => "", chooseAfterDone: () => {}, storedAfterDone: () => "",
  });
  prefs.markRead.renderFirstPercent(50);
  prefs.markRead.renderLongWords(0);
  assert.equal(el("mark-read-first-percent").value, "50");
  assert.equal(el("mark-read-long-words").value, "0");
  assert.equal(prefs.markRead.firstPercentChanged("32"), 32);
  assert.equal(el("mark-read-first-percent").value, "32");
  assert.match(el("mark-read-first-percent-state").textContent, /first 32% of a message over 0 words/);
  assert.equal(el("mark-read-first-percent").getAttribute("aria-invalid"), null);
  // Past the bound the field snaps to it and says so, never silently.
  assert.equal(prefs.markRead.firstPercentChanged("150"), 100);
  assert.equal(el("mark-read-first-percent").value, "100");
  assert.equal(el("mark-read-first-percent").getAttribute("aria-invalid"), "true");
  // Emptied, the previous value comes back; nothing new is kept.
  assert.equal(prefs.markRead.firstPercentChanged(""), 100);
  assert.equal(el("mark-read-first-percent").value, "100");
  assert.match(el("mark-read-first-percent-state").textContent, /^Kept the first 100%/);
  assert.equal(prefs.markRead.longWordsChanged("99999"), 5000);
  assert.equal(el("mark-read-long-words").value, "5000");
  assert.equal(prefs.markRead.longWordsChanged("abc"), 5000, "a non-number did not restore the previous count");
  // The guard off greys both fields out; on lets them be typed in again.
  prefs.markRead.render(true, false, true, true, true, false);
  assert.equal(el("mark-read-first-percent").disabled, true);
  assert.equal(el("mark-read-long-words").disabled, true);
  prefs.markRead.render(true, false, true, true, true, true);
  assert.equal(el("mark-read-first-percent").disabled, false);
  assert.equal(el("mark-read-long-words").disabled, false);
});

test("`#1398 reading-width-handle-gate`: the handle stands on the message column's own edge, never the screen's middle", () => {
  const { readingGripLeft } = VIEW_SETTINGS;
  // Docked at 1280px: the screen runs 0..1280, the message column ends at 700 and the
  // Discuss panel owns the rest. Centred on the screen the handle would stand at
  // 640 + half the reading width, inside the panel; on the column it stands at 700.
  assert.equal(readingGripLeft({ left: 0, right: 700, width: 700 }, { left: 0, width: 1280 }), 700);
  // The same column with the screen offset (a safe-area inset): only the screen's
  // left edge moves the answer.
  assert.equal(readingGripLeft({ left: 24, right: 724, width: 700 }, { left: 24, width: 1280 }), 700);
  // Two columns on a wide screen: the main column's edge, not the second column's.
  assert.equal(readingGripLeft({ left: 0, right: 1720, width: 1720 }, { left: 0, width: 3440 }), 1720);
});

test("`#2862 vibe-talk-windowed-lists-setting`: Message loading draws the kept choice, keeps a new one with a read-back, and says what it does", () => {
  const { mountMessageLoading } = VIEW_SETTINGS;
  const { MESSAGE_LOADING_WORDS, messageLoadingWords } = PRESENT_SETTINGS;
  const nodes = { "message-loading": { value: "" }, "message-loading-state": { textContent: "" } };
  const kept = new Map();
  const key = "vibe-talk.voice.message-loading";
  // A device's settings over a map, held to the setting's own reader and writer as core/settings keeps them.
  const deviceSettings = (refuse = false) => ({
    get: (setting) => setting.read(kept.get(setting.key) ?? null),
    keep: (setting, value) => { if (!refuse) kept.set(setting.key, setting.write(value)); },
    keptAs: (setting, value) => kept.get(setting.key) === setting.write(value),
  });
  let settings = deviceSettings();
  const control = mountMessageLoading({ lookup: (id) => nodes[id], deviceSettings: () => settings });
  assert.equal(control.stored(), "balanced", "a device that never chose is not Balanced");
  control.render();
  assert.equal(nodes["message-loading"].value, "balanced");
  for (const choice of ["eager", "lazy", "balanced"]) {
    nodes["message-loading"].value = choice;
    control.changed();
    assert.deepStrictEqual([kept.get(key), control.stored(), nodes["message-loading"].value], [choice, choice, choice], choice);
    assert.equal(nodes["message-loading-state"].textContent, `Saved. ${MESSAGE_LOADING_WORDS[choice]}`);
  }
  // Anything else the select could carry is Balanced, never kept as written.
  nodes["message-loading"].value = "turbo";
  control.changed();
  assert.equal(kept.get(key), "balanced");
  // A browser that keeps nothing says so, draws what is in force, and claims nothing was saved.
  kept.clear();
  settings = deviceSettings(true);
  nodes["message-loading"].value = "eager";
  control.changed();
  assert.equal(nodes["message-loading"].value, "balanced", "the select shows a choice that is not in force");
  assert.equal(nodes["message-loading-state"].textContent, messageLoadingWords(false, "balanced"));
  assert.match(nodes["message-loading-state"].textContent, /refused/);
  assert.doesNotMatch(Object.values(MESSAGE_LOADING_WORDS).join(" "), /window(?:ed)? list/i, "the old name is back in the words");
});

test("`#3469` review: Settings' labels go whole with their editor, a late read draws nothing, and a group write doesn't re-read behind itself", async () => {
  const { mountLabels } = VIEW_SETTINGS;
  class LabelNode {
    constructor(tag = "div") {
      this.tagName = tag.toUpperCase();
      this.children = [];
      this.hidden = false;
      this.disabled = false;
      this.checked = false;
      this.value = "";
      this.className = "";
      this.title = "";
      this._text = "";
      this.attributes = new Map();
      this.listeners = new Map();
    }
    get textContent() { return this._text + this.children.map((kid) => kid.textContent ?? "").join(""); }
    set textContent(value) { this._text = String(value ?? ""); this.children = []; }
    append(...kids) { this.children.push(...kids); }
    replaceChildren(...kids) { this._text = ""; this.children = [...kids]; }
    setAttribute(name, value) { this.attributes.set(name, String(value)); }
    getAttribute(name) { return this.attributes.get(name) ?? null; }
    addEventListener(type, fn) { this.listeners.set(type, [...(this.listeners.get(type) || []), fn]); }
    fire(type) { for (const fn of this.listeners.get(type) || []) fn({ type }); }
    all() { return this.children.flatMap((kid) => [kid, ...kid.all()]); }
  }
  const els = new Map();
  const lookup = (id) => {
    if (!els.has(id)) els.set(id, new LabelNode());
    return els.get(id);
  };
  const data = {
    labels: [{ name: "kvm", count: 3 }, { name: "kvms", count: 1 }],
    plain: [{ name: "merge queue", count: 2 }],
    groups: [{ id: 4, display: "gates", spellings: ["gate"] }],
  };
  const calls = [];
  const held = [];
  let holdNext = false;
  const request = (path, options) => {
    calls.push(`${options.method} ${path}`);
    if (holdNext) {
      holdNext = false;
      return new Promise((resolve) => held.push(resolve));
    }
    return Promise.resolve(path === "/api/v1/labels" ? data : { groups: data.groups });
  };
  const settle = async () => { for (let at = 0; at < 5; at += 1) await new Promise((r) => setImmediate(r)); };
  const was = globalThis.document;
  globalThis.document = { createElement: (tag) => new LabelNode(tag) };
  try {
    const view = mountLabels({
      lookup, request,
      openLabel: () => {},
      guard: (run) => () => { void run(); },
    });
    await view.refresh();
    assert.match(lookup("labels-list").textContent, /merge queue/);
    assert.deepStrictEqual(view.expand("gates"), ["gate"]);
    // Two spellings checked and the editor open on them, the reader's own
    // filter words and sort set beside it.
    for (const box of lookup("labels-list").all().filter((node) => node.tagName === "INPUT" && !node.disabled)) {
      box.checked = true;
      box.fire("change");
    }
    lookup("labels-filter").value = "kv";
    lookup("labels-sort").fire("click");
    lookup("labels-combine").fire("click");
    assert.equal(lookup("label-group-dialog").hidden, false);
    assert.match(lookup("label-group-spellings").value, /kvm/);
    // The group write is on the wire when the credential goes.
    holdNext = true;
    lookup("label-group-save").fire("click");
    await settle();
    assert.equal(calls.at(-1), "POST /api/v1/label-groups");
    view.forget();
    assert.deepStrictEqual(
      [lookup("labels-list").children.length, lookup("label-group-dialog").hidden,
        lookup("label-group-name").value, lookup("label-group-spellings").value,
        lookup("label-group-title").textContent, lookup("labels-combine").textContent,
        view.dropdownEntries(), view.expand("gates")],
      [0, true, "", "", "", "Combine (0)", [], ["gates"]],
      "the hidden list, its editor or the drop-down's rows kept the labels");
    assert.deepStrictEqual([lookup("labels-filter").value, lookup("labels-sort").textContent],
      ["kv", "Sort: A–Z"], "the reader's filter or sort went with the credential");
    const askedAtForget = calls.length;
    held[0]({ groups: data.groups });
    await settle();
    assert.equal(calls.length, askedAtForget, "a forgotten group write re-read the labels behind itself");
    // A read held across a second forget lands nothing and says nothing.
    holdNext = true;
    const reading = view.refresh();
    view.forget();
    held[1](data);
    await reading;
    assert.equal(lookup("labels-list").children.length, 0, "a late read drew the old labels back");
    assert.doesNotMatch(lookup("labels-state").textContent, /3 labels/);
    // The next credential reads its own, under the filter still standing.
    await view.refresh();
    assert.match(lookup("labels-list").textContent, /#kvm/);
  } finally {
    globalThis.document = was;
  }
});
