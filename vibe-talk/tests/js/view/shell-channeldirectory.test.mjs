// Tests for web/src/view/shell/channeldirectory.ts on its own (`#624 voice-page-modularity`):
// what a channel is called, the grouping by service, the remembered channel, and taking the
// server's channel list in. The page's behaviour over the same factory is in ../page/.

import { test } from "node:test";
import assert from "node:assert/strict";

import { moduleForTests } from "../../../web/build.mjs";

const SHELL = await moduleForTests("src/view/shell/index.ts");

function fakeElement(tag) {
  return {
    tag, value: "", textContent: "", children: [],
    setAttribute(name, value) { this[name] = value; },
    append(...kids) { this.children.push(...kids); },
    replaceChildren() { this.children = []; },
  };
}
globalThis.document = { createElement: (tag) => fakeElement(tag) };

function makeView() {
  const calls = [];
  const state = {
    channels: [
      { id: "1", label: "#general", provider: "slack" },
      { id: "2", label: "random", alias: "  the lounge ", provider: "slack" },
      { id: "3", label: "dev", provider: "discord" },
      { id: "4", label: "orphan", provider: "gone" },
    ],
    providers: new Map([
      ["slack", { name: "Slack" }],
      ["discord", { name: "Slack" }],
    ]),
    selected: "2",
    // The list above stands adopted unless a case says nothing has landed yet.
    adopted: true,
    windowItems: new Map(),
    device: new Map([["active-key", "3"]]),
    select: fakeElement("select"),
    pickerHidden: new Set(),
    documents: null,
    listeners: [],
    tasks: [],
  };
  state.select.focus = () => calls.push("picker focus");
  state.select.showPicker = () => calls.push("picker open");
  const directory = {
    providerName: () => "",
    learnProviders: (providers) => { calls.push(["learnProviders", providers]); return providers; },
    providerOf: (id) => state.providers.get(state.channels.find((c) => c.id === id)?.provider) ?? null,
    providers: () => state.providers,
    channels: () => state.channels,
    channelIds: () => state.adopted ? state.channels.map((c) => String(c.id)) : null,
    known: (id) => state.channels.find((c) => c.id === id) ?? null,
    capabilities: () => ({}),
    setChannels: (channels) => { state.channels = channels; state.adopted = true; },
    setHidden: (channels) => { calls.push(["setHidden", channels.length]); },
  };
  const view = SHELL.createChannelDirectoryView({
    directory: () => directory,
    activeChannelKey: "active-key",
    el: () => state.select,
    selectedChannelId: () => state.selected,
    selectionOwner: () => ({
      selectChannel: (id) => { calls.push(["selectChannel", id]); state.selected = id; for (const one of state.listeners) one({ channelId: id }); },
      subscribe: (one) => { state.listeners.push(one); return () => {}; },
    }),
    pickerHidden: { ids: () => new Set(state.pickerHidden), hidden: (id) => state.pickerHidden.has(String(id)) },
    renderLiveState: () => calls.push("renderLiveState"),
    keepWindowItem: (key, value) => { if (value === null) state.windowItems.delete(key); else state.windowItems.set(key, value); },
    windowItem: (key) => state.windowItems.get(key) ?? null,
    deviceStorage: () => ({
      getItem: (key) => state.device.get(key) ?? null,
      setItem: (key, value) => state.device.set(key, value),
      removeItem: (key) => state.device.delete(key),
    }),
    fromProvider: () => calls.push("fromProvider"),
    saveCacheChannels: () => calls.push("saveCacheChannels"),
    learnProviderAccounts: () => calls.push("learnProviderAccounts"),
    boxes: () => ({
      fillServiceSelect: () => calls.push("fillServiceSelect"),
      fillSettingsSelect: () => calls.push("fillSettingsSelect"),
      renderHiddenChannels: () => calls.push("renderHiddenChannels"),
    }),
    documentsPicker: () => state.documents,
    allChannels: "*",
    // The tasks the view asks for, run by the test: a key's own task ends when it says so.
    afterThisTask: (act) => state.tasks.push(act),
  });
  return { view, state, calls };
}

test("a channel is called by its alias, trimmed, else its label or id", () => {
  const { view } = makeView();
  assert.equal(view.channelName({ id: "9", label: "builds", alias: "  ci " }), "ci");
  assert.equal(view.channelName({ id: "9", label: "builds", alias: "   " }), "builds");
  assert.equal(view.channelName({ id: "9" }), "9");
  assert.equal(view.channelName(null), "this channel");
  assert.equal(view.pickerName("#general"), "general");
  assert.equal(view.pickerName("##  spaced"), "spaced");
  assert.equal(view.chatServiceName(), "the chat service");
});

test("channels group by service in server order, the undescribed last", () => {
  const { view } = makeView();
  // Two services share the name Slack, so each heading carries its key.
  assert.equal(view.serviceLabel("slack"), "Slack (slack)");
  const groups = view.channelGroups();
  assert.deepEqual(groups.map((g) => [g.heading, g.channels.map((c) => c.id)]), [
    ["Slack (slack)", ["1", "2"]],
    ["Slack (discord)", ["3"]],
    ["Not connected", ["4"]],
  ]);
  assert.equal(view.channelsGrouped(), true);
  assert.deepEqual(view.channelsInPickerOrder().map((c) => c.id), ["1", "2", "3", "4"]);
  assert.equal(view.knownChannel("3")?.label, "dev");
  assert.equal(view.knownChannel("nope"), null);
});

test("the remembered channel is this window's first, the device's second", () => {
  const { view, state } = makeView();
  assert.equal(view.storedActiveChannel(), "3");
  view.rememberActiveChannel();
  assert.equal(view.storedActiveChannel(), "2");
  assert.equal(state.device.get("active-key"), "3");
  view.rememberActiveChannel(true);
  assert.equal(state.device.get("active-key"), "2");
});

test("`#3417` + `#3418` x `#265`: a redraw before any list lands forgets no window's channel, and an adopted empty list still does", () => {
  const { view, state, calls } = makeView();
  const listed = state.channels;
  // The boot, as a reload has it: a view is shown — which redraws the picker
  // outright — before the saved shell or client-config adopts a list. This
  // window was left on 1, while another chose 2 last, so 2 is the device's.
  state.adopted = false;
  state.channels = [];
  state.selected = "";
  state.windowItems.set("active-key", "1");
  state.device.set("active-key", "2");
  view.settleChannelPicker();
  view.fillChannelSelect("discord-channel");
  assert.equal(state.windowItems.get("active-key"), "1", "a redraw with nothing landed erased this window's channel");
  assert.deepEqual(calls, [], "a redraw with nothing landed chose a channel");
  assert.equal(state.selected, "");
  assert.deepEqual(state.select.children, []);

  // The list landing is what opens the window, on its own channel rather than
  // the one chosen last elsewhere, and a reload takes no choice back.
  view.adoptChannelList({ channels: listed });
  assert.equal(state.selected, "1", "the reload took the channel another window chose");
  assert.equal(state.windowItems.get("active-key"), "1");
  assert.equal(state.device.get("active-key"), "2", "a reload was taken for a choice");

  // Adopted and empty is a different answer: the server lists none, so the
  // selection and this window's memory of it really do give way.
  view.adoptChannelList({ channels: [] });
  assert.equal(state.selected, "");
  assert.equal(state.windowItems.has("active-key"), false, "an adopted empty list left a channel nobody lists");
  assert.deepEqual(state.select.children, []);
});

test("adopting a list stores it, redraws both pickers, and keeps the showing channel", () => {
  const { view, state, calls } = makeView();
  view.adoptChannelList({ channels: state.channels, hidden_channels: [{ id: "8" }] });
  assert.deepEqual(calls, [
    ["setHidden", 1], "saveCacheChannels", "fillServiceSelect",
    ["selectChannel", "2"], "fillSettingsSelect", "renderHiddenChannels",
  ]);
  // Grouped: three optgroups, the showing channel's name without its '#'.
  assert.deepEqual(state.select.children.map((g) => g.label), ["Slack (slack)", "Slack (discord)", "Not connected"]);
  assert.equal(state.select.children[0].children[0].textContent, "general");
  assert.equal(state.select.children[0].children[1].value, "2");
});

/** End every task the view asked to run after this one, in order. */
function runTasks(state) {
  while (state.tasks.length) state.tasks.shift()();
}

/** The picker's drawn options, flattened: [value, words, hidden?] with group headings marked. */
function drawn(select) {
  const out = [];
  for (const child of select.children) {
    if (child.tag === "optgroup") {
      out.push(["group", child.label]);
      for (const option of child.children) out.push([option.value, option.textContent, Boolean(option.hidden)]);
    } else out.push([child.value, child.textContent, Boolean(child.hidden)]);
  }
  return out;
}

test("`#3418 hide-channel`: no Hidden entry while none are hidden, a submenu while some are", () => {
  const { view, state, calls } = makeView();
  view.fillChannelSelect("discord-channel");
  assert.ok(!drawn(state.select).some(([value]) => value === "*hidden"), "a Hidden entry with nothing hidden");

  // Hide one channel of each service, reading a visible one.
  state.pickerHidden = new Set(["1", "3"]);
  view.fillChannelSelect("discord-channel");
  assert.deepEqual(drawn(state.select), [
    ["group", "Slack (slack)"], ["2", "the lounge", false],
    ["group", "Not connected"], ["4", "orphan", false],
    ["*hidden", "Hidden (2) ›", false],
  ], "the main level still lists a hidden channel, or lacks its Hidden entry");
  assert.deepEqual(view.channelsInPickerOrder().map((c) => c.id), ["2", "4"], "stepping walks into a hidden channel");
  assert.equal(state.selected, "2");

  // Choosing Hidden chooses no channel: the submenu, grouped by service, and it opens.
  calls.length = 0;
  assert.equal(view.choosePickerLevel("*hidden"), true);
  assert.deepEqual(drawn(state.select), [
    // The channel being read rides hidden, so the closed picker still names it.
    ["2", "the lounge", true],
    ["*channels", "‹ Channels", false],
    ["group", "Slack (slack)"], ["1", "general", false],
    ["group", "Slack (discord)"], ["3", "dev", false],
  ]);
  assert.equal(state.selected, "2", "the submenu entry chose a channel");
  assert.equal(state.select["aria-label"], "channel");
  // No requestAnimationFrame in this harness, so the reopen is direct.
  assert.ok(calls.includes("picker open"), `the submenu did not open: ${JSON.stringify(calls)}`);
  assert.equal(view.choosePickerLevel("1"), false, "a channel was taken for a submenu entry");

  // No dismissal blur arrived at all, as where Escape or a click outside an open desktop
  // list leaves focus on the select: once the reopen has settled, leaving alone settles it.
  runTasks(state);
  view.resetPickerLevel();
  assert.ok(drawn(state.select).some(([value]) => value === "*hidden"), "the picker stood in the submenu after being left");
  assert.equal(state.select["aria-label"], "channel");
});

test("`#3418 hide-channel`: the channel being read is named at either level, and a choice elsewhere moves the level", () => {
  const { view, state } = makeView();
  state.pickerHidden = new Set(["2"]);
  state.selected = "2";
  // Reading a hidden channel, the main level carries it as a hidden option of its own:
  // the closed picker names it, the open list doesn't list it.
  view.fillChannelSelect("discord-channel");
  const standing = drawn(state.select).filter(([value]) => value === "2");
  assert.deepEqual(standing, [["2", "the lounge", true]]);
  assert.equal(state.select.value, "2");

  // A search hit or a link chooses a visible channel: the picker follows the selection.
  view.choosePickerLevel("*hidden");
  assert.ok(drawn(state.select).some(([value]) => value === "*channels"));
  state.listeners.forEach((one) => { state.selected = "1"; one({ channelId: "1" }); });
  assert.ok(drawn(state.select).some(([value]) => value === "*hidden"), "the picker stood in the submenu over a visible channel");
  assert.equal(state.select.value, "1");
  // And back into a hidden one.
  state.listeners.forEach((one) => { state.selected = "2"; one({ channelId: "2" }); });
  assert.ok(drawn(state.select).some(([value]) => value === "*channels"), "a hidden channel chosen elsewhere left the picker at the main level");
});

test("`#3418 hide-channel`: a fresh window starts in the picker, and every channel hidden still reads", () => {
  const { view, state } = makeView();
  state.selected = "";
  state.device.clear();
  // The server's first is hidden: a fresh window starts on the first still in the picker.
  state.pickerHidden = new Set(["1"]);
  view.fillChannelSelect("discord-channel");
  assert.equal(state.selected, "2", "a fresh window opened on a hidden channel");
  // A remembered hidden channel is where the reader left off, at its own level.
  const remembered = makeView();
  remembered.state.selected = "";
  remembered.state.device.set("active-key", "1");
  remembered.state.pickerHidden = new Set(["1"]);
  remembered.view.fillChannelSelect("discord-channel");
  assert.equal(remembered.state.selected, "1");
  assert.ok(drawn(remembered.state.select).some(([value]) => value === "*channels"));
  // Every channel hidden: the submenu is the only list, with no way back to an empty one.
  const all = makeView();
  all.state.pickerHidden = new Set(["1", "2", "3", "4"]);
  all.view.fillChannelSelect("discord-channel");
  assert.equal(all.state.selected, "2");
  assert.ok(!drawn(all.state.select).some(([value]) => value === "*channels" || value === "*hidden"));
  assert.equal(drawn(all.state.select).filter(([value]) => ["1", "2", "3", "4"].includes(value)).length, 4);
  // An id no channel has counts for nothing.
  const stale = makeView();
  stale.state.pickerHidden = new Set(["gone"]);
  stale.view.fillChannelSelect("discord-channel");
  assert.ok(!drawn(stale.state.select).some(([value]) => value === "*hidden"), "a stale id made a Hidden entry");
});

test("`#3418 hide-channel`: closed arrows and type-ahead don't pop the submenu, and a dismissal blur doesn't settle it", () => {
  const { view, state, calls } = makeView();
  state.pickerHidden = new Set(["1"]);
  view.fillChannelSelect("discord-channel");
  // A keydown the page hears means the list was closed. ArrowDown onto Hidden, and
  // type-ahead for it, both leave the picker where it stood.
  for (const key of ["ArrowDown", "h", "End"]) {
    calls.length = 0;
    view.notePickerKey(key);
    assert.equal(view.choosePickerLevel("*hidden"), true);
    assert.ok(drawn(state.select).some(([value]) => value === "*hidden"), `${key} opened the submenu`);
    assert.ok(!calls.includes("picker open"), `${key} popped a menu`);
    assert.equal(state.selected, "2");
  }
  // A pointer spends a standing key, and the open list's choice acts.
  view.notePickerKey("ArrowDown");
  view.notePickerPointer();
  assert.equal(view.choosePickerLevel("*hidden"), true);
  assert.ok(drawn(state.select).some(([value]) => value === "*channels"));
  // The dismissal's blur settles nothing; the next one does, and Escape always does.
  view.resetPickerLevel();
  assert.ok(drawn(state.select).some(([value]) => value === "*channels"), "a dismissal blur lost the submenu");
  view.resetPickerLevel();
  assert.ok(drawn(state.select).some(([value]) => value === "*hidden"), "leaving the picker didn't settle it");
  view.choosePickerLevel("*hidden");
  view.resetPickerLevel(true);
  assert.ok(drawn(state.select).some(([value]) => value === "*hidden"), "Escape didn't settle it");
  // Closed arrows in a dismissed submenu don't flip straight back either.
  view.choosePickerLevel("*hidden");
  view.notePickerKey("ArrowDown");
  assert.equal(view.choosePickerLevel("*channels"), true);
  assert.ok(drawn(state.select).some(([value]) => value === "*channels"), "a closed arrow left the submenu");
});

test("`#3418 hide-channel`: a key that opens the picker doesn't refuse the Hidden entry picked from its list", () => {
  const { view, state, calls } = makeView();
  state.pickerHidden = new Set(["1"]);
  view.fillChannelSelect("discord-channel");
  // Space opens a focused picker, on a Mac the arrows open it again rather than stepping
  // it, and Ctrl/Cmd+K with the picker already focused lets the select hear "k" first,
  // since no modifiers are passed. In each case the change the reader makes in the open
  // list comes in a later task than the key, and it acts.
  for (const key of [" ", "ArrowDown", "k"]) {
    calls.length = 0;
    view.notePickerKey(key);
    runTasks(state); // the key's own task ends; its default fired no change
    assert.equal(view.choosePickerLevel("*hidden"), true);
    assert.ok(drawn(state.select).some(([value]) => value === "*channels"),
      `${JSON.stringify(key)} refused the Hidden entry picked from the open list`);
    view.resetPickerLevel(true);
    runTasks(state);
  }
  // The change in the key's own task still doesn't act, and an older key's expiry doesn't
  // spend a newer key's guard: ArrowDown, then type-ahead, then only the arrow's task ends.
  view.notePickerKey("ArrowDown");
  view.notePickerKey("h");
  state.tasks.shift()();
  assert.equal(view.choosePickerLevel("*hidden"), true);
  assert.ok(drawn(state.select).some(([value]) => value === "*hidden"),
    "an older key's expiry let a closed type-ahead open the submenu");
  runTasks(state);
});

test("`#3418 hide-channel`: the dismissal grace covers the dismissal, and leaving settles the level", () => {
  const { view, state } = makeView();
  state.pickerHidden = new Set(["1"]);
  view.fillChannelSelect("discord-channel");
  const inSubmenu = () => drawn(state.select).some(([value]) => value === "*channels");

  // Where showPicker() is refused, a phone dismissal that blurs keeps the submenu
  // reachable for the next tap, whenever that blur arrives.
  state.select.showPicker = () => { throw new Error("NotAllowedError"); };
  view.choosePickerLevel("*hidden");
  runTasks(state);
  view.resetPickerLevel(); // the dismissal's blur
  assert.ok(inSubmenu(), "a dismissal blur lost a submenu showPicker couldn't open");
  // The next tap is the reader acting again, so leaving after it settles the level.
  view.notePickerPointer();
  view.resetPickerLevel();
  assert.ok(!inSubmenu(), "leaving after the next tap didn't settle it");

  // Dismissal doesn't always blur. With no blur at all, Tab away — a keydown on the
  // select, then the blur — and a click elsewhere — a pointerdown, then the blur — are
  // both real departures, and neither is the spared blur.
  for (const leave of [() => view.notePickerKey("Tab"), () => view.notePickerPointer()]) {
    view.choosePickerLevel("*hidden");
    runTasks(state);
    leave();
    view.resetPickerLevel();
    assert.ok(!inSubmenu(), "a real departure was taken for the dismissal's blur");
  }

  // Where the picker reopened, the grace ends a task later: a blur already on its way
  // still counts as the dismissal's, and one after that settles the level on its own.
  delete state.select.showPicker;
  state.select.showPicker = () => {};
  view.choosePickerLevel("*hidden");
  view.resetPickerLevel(); // before the grace's task ends
  assert.ok(inSubmenu(), "a dismissal blur on its way reset the level under the open list");
  runTasks(state);
  view.choosePickerLevel("*channels");
  runTasks(state);
  view.choosePickerLevel("*hidden");
  runTasks(state);
  view.resetPickerLevel();
  assert.ok(!inSubmenu(), "leaving a reopened submenu didn't settle it");

  // An older choice's expiry doesn't spend a newer choice's grace.
  view.choosePickerLevel("*hidden");
  view.resetPickerLevel(true);
  view.choosePickerLevel("*hidden");
  state.tasks.shift()(); // only the older choice's task ends
  view.resetPickerLevel();
  assert.ok(inSubmenu(), "an older choice's expiry spent the newer grace");
  runTasks(state);

  // Focus elsewhere by the time the reopen runs means the reader has left, whatever blur
  // the dismissal spared, so the level settles there rather than standing in the submenu.
  view.resetPickerLevel(true);
  document.body = {};
  document.activeElement = {};
  try {
    view.choosePickerLevel("*hidden");
  } finally {
    delete document.activeElement;
    delete document.body;
  }
  assert.ok(!inSubmenu(), "the picker stood in the submenu after focus moved on");
  runTasks(state);
});

test("`#3417` + `#3418`: the directory draws the current subject, and a level never loses it", () => {
  const { view, state } = makeView();
  state.channels = [
    { id: "alpha", label: "alpha", provider: "slack" },
    { id: "beta", label: "beta", provider: "slack" },
    { id: "quiet", label: "quiet", provider: "slack" },
  ];
  state.selected = "alpha";
  state.pickerHidden = new Set(["quiet"]);
  state.select.title = "Which channel this view is reading.";
  // Documents is scoped to a visible channel nobody is reading. All
  // stands first, and the hidden channel is only under Hidden.
  state.documents = { scope: "beta" };
  view.settleChannelPicker();
  assert.deepEqual(drawn(state.select), [
    ["*", "All", false], ["alpha", "alpha", false],
    ["beta", "beta", false], ["*hidden", "Hidden (1) ›", false],
  ]);
  assert.equal(state.select.value, "beta");
  assert.equal(state.select["aria-label"], "documents channel");

  // Looking through Hidden changes the level alone: beta rides as the
  // standing option, All is still first, and alpha doesn't appear just
  // because it's being read behind Documents.
  view.choosePickerLevel("*hidden");
  assert.deepEqual(drawn(state.select), [
    ["*", "All", false], ["beta", "beta", true],
    ["*channels", "‹ Channels", false], ["quiet", "quiet", false],
  ], "browsing Hidden lost the visible scope, or drew the reading channel instead");
  assert.equal(state.select.value, "beta");
  assert.equal(state.selected, "alpha", "a level moved the channel being read");
  assert.equal(state.select["aria-label"], "documents channel",
    "the submenu contested Documents' label");
  // The reading selection's own projection writes alpha in when it
  // changes behind Documents; its subscription redraws the level being
  // browsed rather than leaving that value standing.
  state.select.value = "alpha";
  state.listeners.forEach((one) => one({ channelId: "alpha" }));
  assert.equal(state.select.value, "beta", "a reading change behind Documents took the picker");
  assert.ok(drawn(state.select).some(([value]) => value === "*channels"));

  // Leaving follows the scope in both directions, never alpha.
  view.resetPickerLevel(true);
  assert.ok(drawn(state.select).some(([value]) => value === "*hidden"));
  state.documents = { scope: "quiet" };
  view.settleChannelPicker();
  assert.deepEqual(drawn(state.select), [
    ["*", "All", false], ["*channels", "‹ Channels", false], ["quiet", "quiet", false],
  ]);
  view.choosePickerLevel("*channels");
  assert.deepEqual(drawn(state.select).filter(([value]) => value === "quiet"),
    [["quiet", "quiet", true]], "the main level lost the hidden scope");
  view.resetPickerLevel(true);
  assert.ok(drawn(state.select).some(([value]) => value === "*channels"),
    "leaving settled on the reading channel's level, not the scope's");

  // A view switch redraws outright. Keeping only the value would leave
  // All and beta's standing option over a channel that isn't even drawn.
  state.documents = null;
  view.settleChannelPicker();
  assert.deepEqual(drawn(state.select), [
    ["alpha", "alpha", false], ["beta", "beta", false], ["*hidden", "Hidden (1) ›", false],
  ]);
  assert.equal(state.select.value, "alpha");
  assert.equal(state.select.title, "Which channel this view is reading.");
  assert.equal(state.select["aria-label"], "channel");

  // Every channel hidden still has All over Documents, and no entry to
  // an empty level. All is the global list, hidden channels included.
  state.pickerHidden = new Set(["alpha", "beta", "quiet"]);
  state.documents = { scope: null };
  view.settleChannelPicker();
  assert.deepEqual(drawn(state.select).map(([value]) => value), ["*", "alpha", "beta", "quiet"]);
  assert.equal(state.select.value, "*");
});

test("`#3417` + `#3418`: Alt+arrows walk All and the main level, and leave a hidden scope", () => {
  const visible = [{ id: "alpha" }, { id: "beta" }];
  let scope = "quiet";
  const keys = SHELL.createChannelKeys({
    channelOnScreen: () => false,
    picker: () => ({ hidden: false, disabled: false, focus: () => {} }),
    channelsInPickerOrder: () => visible,
    selectedChannelId: () => "alpha",
    chooseChannel: () => assert.fail("Documents stepping chose a reading channel"),
    changeChannel: () => assert.fail("Documents stepping read a channel"),
    settleFocus: () => {},
    documentsOnScreen: () => true,
    documentsScope: () => scope,
    chooseDocumentsScope: (value) => { scope = value === "*" ? null : value; },
    allChannels: "*",
  });
  // From a scope the order doesn't contain, down enters at its head and
  // up at its last channel, exactly as stepping from a hidden channel
  // being read does. Neither direction sticks or walks into quiet again.
  assert.equal(keys.stepChannel({ key: "ArrowDown" }), true);
  assert.equal(scope, null, "Alt+down from a hidden scope didn't reach All");
  scope = "quiet";
  assert.equal(keys.stepChannel({ key: "ArrowUp" }), true);
  assert.equal(scope, "beta", "Alt+up from a hidden scope didn't reach the last shown channel");
  // All and the ends still stop rather than wrapping.
  assert.equal(keys.stepChannel({ key: "ArrowDown" }), true);
  assert.equal(scope, "beta");
  scope = null;
  assert.equal(keys.stepChannel({ key: "ArrowUp" }), true);
  assert.equal(scope, null);
  // With every channel hidden the order is All alone, so either key
  // leaves a hidden scope for the one choice that widens the list.
  visible.length = 0;
  for (const key of ["ArrowDown", "ArrowUp"]) {
    scope = "quiet";
    assert.equal(keys.stepChannel({ key }), true);
    assert.equal(scope, null, `${key} stranded a hidden scope with nothing shown`);
  }
});
