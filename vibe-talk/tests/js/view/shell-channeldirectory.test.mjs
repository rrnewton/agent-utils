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
    windowItems: new Map(),
    device: new Map([["active-key", "3"]]),
    select: fakeElement("select"),
    pickerHidden: new Set(),
    listeners: [],
  };
  state.select.focus = () => calls.push("picker focus");
  state.select.showPicker = () => calls.push("picker open");
  const directory = {
    providerName: () => "",
    learnProviders: (providers) => { calls.push(["learnProviders", providers]); return providers; },
    providerOf: (id) => state.providers.get(state.channels.find((c) => c.id === id)?.provider) ?? null,
    providers: () => state.providers,
    channels: () => state.channels,
    known: (id) => state.channels.find((c) => c.id === id) ?? null,
    capabilities: () => ({}),
    setChannels: (channels) => { state.channels = channels; },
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

  // The dismissal's own blur settles nothing; leaving the picker goes back to the channel.
  view.resetPickerLevel();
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
