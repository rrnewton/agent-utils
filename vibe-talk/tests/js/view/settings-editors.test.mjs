// The Settings editors' instance and lifetime boundaries, held without the legacy page.
// Page suites retain the controls' behavior; these exercise independent owners and delayed replies
// through their injected capabilities (#624 voice-page-modularity).

import { test } from "node:test";
import assert from "node:assert/strict";

import { moduleForTests } from "../../../web/build.mjs";

const { mountAgentSettings, mountAgentPrefix, mountChannelHistory, mountChannelSettings, mountNoiseRules, mountOwnReadApply, mountServerCache, mountUpstreamClear } = await moduleForTests("src/view/settings/index.ts");
const { OWN_READ_APPLY_ARM_MS } = await moduleForTests("src/view/settings/ownread.ts");

/** A request whose completion the test orders against another request or an edit. */
function delayed() {
  let resolve;
  let reject;
  const promise = new Promise((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject };
}

/** A stand-in node with just the surface these boxes draw through. */
function editorNode() {
  return {
    value: "", checked: false, disabled: false, hidden: false, textContent: "", className: "",
    children: [], listeners: {}, attrs: {}, focused: false,
    setAttribute(kind, value) { this.attrs[kind] = String(value); },
    append(...kids) { this.children.push(...kids); },
    replaceChildren(...kids) { this.children = kids; },
    addEventListener(kind, run) { this.listeners[kind] = run; },
    focus() { this.focused = true; },
    blur() {},
  };
}

/** Run `act` with the `document.createElement` the channel box's lists need. */
async function withEditorDocument(act) {
  const was = globalThis.document;
  globalThis.document = { createElement: () => editorNode() };
  try { return await act(); } finally {
    if (was === undefined) delete globalThis.document;
    else globalThis.document = was;
  }
}

/** One page's nodes, requests and clock, with no browser globals shared with another page. */
function editorPage() {
  const nodes = new Map();
  const timers = new Map();
  const requests = [];
  const statuses = [];
  const reloads = [];
  let nextTimer = 0;
  let lookupCount = 0;
  let generation = 0;
  let answer = async () => { throw new Error("unexpected request"); };
  const deps = {
    lookup(id) {
      lookupCount += 1;
      if (!nodes.has(id)) nodes.set(id, editorNode());
      return nodes.get(id);
    },
    decoded(type, path, options) {
      requests.push({ type, path, options });
      return answer(path, options);
    },
    request(path, options) {
      requests.push({ path, options });
      return answer(path, options);
    },
    writable: () => true,
    showError: (text) => statuses.push(text),
    setStatus: (text) => statuses.push(text),
    addDetail: (text) => statuses.push(text),
    setTimeout(run, ms) {
      const id = ++nextTimer;
      timers.set(id, { run, ms });
      return id;
    },
    clearTimeout(id) { timers.delete(id); },
    clearArmedMs: () => 4000,
    selectedChannel: () => "one",
    reloadChannel: async (options) => { reloads.push(options); },
    guard: (run) => () => { void run(); },
    // The credential one act belongs to (`#3469`); `moveCredential` is
    // the forget a capture inside it would have run.
    captureCredential: () => { const mine = generation; return () => mine === generation; },
    tally: () => ({ matched: 0, total: 0 }),
    status: (text) => statuses.push(text),
  };
  return {
    deps, nodes, timers, requests, statuses, reloads,
    lookups: () => lookupCount,
    moveCredential: () => { generation += 1; },
    answer: (run) => { answer = run; },
    expire() {
      const pending = [...timers.values()];
      timers.clear();
      for (const { run } of pending) run();
    },
  };
}

const promptView = (fields = {}) => ({
  instructions: "Keep it brief.", system_prompt: "My prompt", delivery: "page", changeable: true,
  max_instructions_chars: 4000, max_system_prompt_chars: 20000, prompt_version: 2,
  system_prompt_edited: true, edited_from_version: 1, ...fields,
});
const prefixView = (prefix) => ({ prefix, default_prefix: "[default] ", custom: true, changeable: true, max_chars: 100 });

test("`#624 voice-page-modularity`: editor construction is inert, instances share no settings, and switch readers cannot write the owner", () => {
  const a = editorPage();
  const b = editorPage();
  const first = mountAgentSettings(a.deps);
  const second = mountAgentSettings(b.deps);
  const firstPrefix = mountAgentPrefix(a.deps);
  const secondPrefix = mountAgentPrefix(b.deps);
  assert.equal(a.lookups(), 0);
  assert.equal(b.lookups(), 0);
  assert.equal(a.requests.length + b.requests.length, 0);
  assert.equal(a.timers.size + b.timers.size, 0);

  first.applySendSetting({ ask_before_send: false, changeable: true });
  second.applySendSetting({ ask_before_send: true, changeable: false });
  const held = first.sendSetting();
  held.ask_before_send = true;
  held.changeable = false;
  assert.deepStrictEqual(first.sendSetting(), { ask_before_send: false, changeable: true });
  assert.deepStrictEqual(second.sendSetting(), { ask_before_send: true, changeable: false });

  firstPrefix.apply(prefixView("[first] "));
  secondPrefix.apply(prefixView("[second] "));
  firstPrefix.apply(prefixView("[changed] "));
  assert.equal(a.nodes.get("voice-post-prefix").value, "[changed] ");
  assert.equal(b.nodes.get("voice-post-prefix").value, "[second] ");
});

test("`#624 voice-page-modularity`: a prefix owner's older read cannot overwrite its newer read or a write begun after it", async () => {
  const page = editorPage();
  const owner = mountAgentPrefix(page.deps);
  owner.apply(prefixView("[initial] "));
  const older = delayed();
  page.answer(() => older.promise);
  const oldRead = owner.refresh();
  const newer = delayed();
  page.answer(() => newer.promise);
  const newRead = owner.refresh();
  newer.resolve(prefixView("[newer] "));
  await newRead;
  older.resolve(prefixView("[older] "));
  await oldRead;
  assert.equal(page.nodes.get("voice-post-prefix").value, "[newer] ");

  const beforeWrite = delayed();
  page.answer(() => beforeWrite.promise);
  const read = owner.refresh();
  page.nodes.get("voice-post-prefix").value = "[typed] ";
  const saving = delayed();
  page.answer(() => saving.promise);
  const save = owner.save(false);
  beforeWrite.resolve(prefixView("[stale] "));
  await read;
  assert.equal(page.nodes.get("voice-post-prefix").value, "[typed] ");
  assert.equal(page.nodes.get("save-voice-post-prefix").disabled, true);
  saving.resolve(prefixView("[typed] "));
  await save;
  assert.equal(page.nodes.get("voice-post-prefix").value, "[typed] ");
  assert.match(page.nodes.get("voice-post-prefix-state").textContent, /^Saved\./);
});

test("`#624 voice-page-modularity`: disposing a prefix owner drops its pending read without touching another editor", async () => {
  const a = editorPage();
  const b = editorPage();
  const first = mountAgentPrefix(a.deps);
  const second = mountAgentPrefix(b.deps);
  first.apply(prefixView("[first] "));
  second.apply(prefixView("[second] "));
  const pending = delayed();
  a.answer(() => pending.promise);
  const read = first.refresh();
  first.dispose();
  const before = a.lookups();
  pending.resolve(prefixView("[too late] "));
  await read;
  assert.equal(a.lookups(), before, "a retired owner drew a pending answer");
  assert.equal(a.nodes.get("voice-post-prefix").value, "[first] ");
  assert.equal(b.nodes.get("voice-post-prefix").value, "[second] ");
});

test("`#624 voice-page-modularity`: disposing the prompt editor clears only its Restore timer, without drawing", async () => {
  const a = editorPage();
  const b = editorPage();
  const first = mountAgentSettings(a.deps);
  const second = mountAgentSettings(b.deps);
  first.applyPrompt(promptView());
  second.applyPrompt(promptView({ system_prompt: "Another prompt" }));
  await first.restoreSystemPrompt();
  await second.restoreSystemPrompt();
  assert.equal(a.timers.size, 1);
  assert.equal(b.timers.size, 1);
  const before = a.lookups();
  first.dispose();
  assert.equal(a.timers.size, 0);
  assert.equal(a.lookups(), before);
  assert.equal(b.timers.size, 1, "disposing one instance cancelled another's timer");
  b.expire();
  assert.equal(b.nodes.get("restore-voice-system-prompt").textContent, "Restore the shipped prompt");
  assert.equal(a.requests.length + b.requests.length, 0, "arming or retiring Restore saved a prompt");
});

test("`#624 voice-page-modularity`: Apply's receipt is instance-owned and a failed Undo resumes after the batches already restored", async () => {
  const a = editorPage();
  const b = editorPage();
  const first = mountOwnReadApply(a.deps);
  const second = mountOwnReadApply(b.deps);
  assert.equal(a.lookups() + b.lookups(), 0);
  a.answer(async () => ({ changes: [{ channel: { id: "one" }, messages: Array.from({ length: 1002 }, (_, i) => String(i)) }] }));
  await first.apply();
  assert.equal(a.requests.length, 0);
  assert.equal([...a.timers.values()][0].ms, OWN_READ_APPLY_ARM_MS);
  assert.equal(b.timers.size, 0);
  await first.apply();
  assert.equal(a.timers.size, 0);
  assert.equal(a.reloads.length, 1);

  let fail = true;
  a.answer(async (_path, { body }) => {
    if (body.messages.length === 2 && fail) throw new Error("the last batch was refused");
    return null;
  });
  await assert.rejects(first.undo(), /last batch was refused/);
  assert.equal(a.nodes.get("own-read-undo").hidden, false);
  assert.match(a.nodes.get("own-read-state").textContent, /Put 1000 back/);
  assert.deepStrictEqual(a.requests.slice(1).map(({ options }) => options.body.messages.length), [1000, 2]);
  fail = false;
  await first.undo();
  assert.deepStrictEqual(a.requests.slice(1).map(({ options }) => options.body.messages), [
    Array.from({ length: 1000 }, (_, i) => String(i)), ["1000", "1001"], ["1000", "1001"],
  ], "the retry repeated a completed batch or lost the unfinished receipt");
  assert.equal(a.reloads.length, 2);
  await second.undo();
  assert.equal(b.requests.length, 0, "another instance could undo the first's receipt");
  await second.apply();
  second.dispose();
  assert.equal(b.timers.size, 0);
});

// `#3469` fold: Settings' boxes and the work they already had on the wire. The
// page suite stages their timers through a refusal; these hold one request at
// a time, because that's the only way to stand in the interval a forget
// leaves open and say what the next batch, or the next channel, did.
const settleEditors = async () => { for (let i = 0; i < 20; i += 1) await Promise.resolve(); };

test("`#3469` fold: an own-read batch on the wire can't re-show Undo, and the next batch never goes", async () => {
  for (const ending of ["refused", "answered"]) {
    const page = editorPage();
    const owner = mountOwnReadApply(page.deps);
    page.answer(async () => ({ changes: [
      { channel: { id: "one" }, messages: Array.from({ length: 1002 }, (_, i) => String(i)) },
      { channel: { id: "two" }, messages: ["elsewhere"] },
    ] }));
    await owner.apply();
    await owner.apply();
    assert.equal(page.nodes.get("own-read-undo").hidden, false, "fixture: no receipt stands");
    // Armed again beside the receipt, so the forget has a confirmation to
    // disarm as well as a button to take down.
    await owner.apply();
    assert.equal(page.timers.size, 1);

    const batch = delayed();
    page.answer(() => batch.promise);
    const undoing = owner.undo().then(() => null, (error) => error);
    assert.equal(page.requests.length, 2, "fixture: the first batch isn't on the wire");

    owner.forget();
    assert.deepStrictEqual([page.nodes.get("own-read-undo").hidden,
      page.nodes.get("own-read-state").textContent,
      page.nodes.get("own-read-apply").textContent, page.timers.size],
      [true, "", "Apply to existing messages", 0]);
    if (ending === "refused") batch.reject(new Error("the credential changed"));
    else batch.resolve(null);
    await undoing;
    await settleEditors();
    assert.equal(page.requests.length, 2,
      `${ending}: the Undo carried on to its next batch after the forget`);
    assert.equal(page.nodes.get("own-read-undo").hidden, true,
      `${ending}: a batch on the wire re-showed Undo over the clear`);
    assert.equal(page.nodes.get("own-read-state").textContent, "",
      `${ending}: a batch on the wire wrote its sentence over the clear`);
    await owner.undo();
    assert.equal(page.requests.length, 2, `${ending}: the forgotten receipt still restores`);
  }
});

test("`#3469` fold: an All-channels Save stops inside its loop, and reopening reads afresh", async () => {
  const page = editorPage();
  page.deps.lookup("screen-settings").hidden = false;
  const owner = mountUpstreamClear({
    ...page.deps,
    offered: () => true,
    allChannels: () => ["one", "two", "three"],
    allChannelsChosen: () => true,
    serviceOf: () => "Google Chat",
    channelCount: () => 3,
    nameOf: (id) => id,
  });
  const view = (id, mode = "off") => ({ channel: { id }, provider_name: "Google Chat",
    supported: true, mode, failures: 0, pending: false });
  page.answer(async (path) => view(path.split("/").at(-2)));
  owner.render();
  await settleEditors();
  assert.equal(page.requests.length, 3, "fixture: All channels wasn't read whole");
  page.nodes.get("upstream-clear-mode").value = "on";

  const first = delayed();
  page.answer((path, options) => (options?.method === "PUT" && path.includes("/one/")
    ? first.promise : Promise.resolve(view(path.split("/").at(-2), "on"))));
  const saving = owner.save();
  await settleEditors();
  assert.deepStrictEqual(page.requests.slice(3).map(({ path, options }) => `${options.method} ${path}`),
    ["PUT /api/v1/channels/one/upstream-clear"], "fixture: the Save isn't on its first channel");

  owner.forget();
  assert.deepStrictEqual([page.nodes.get("upstream-clear-state").textContent,
    page.nodes.get("upstream-clear-mode").value, page.nodes.get("upstream-clear-push").hidden,
    page.nodes.get("upstream-clear-save").disabled], ["", "off", true, true]);
  first.resolve(view("one", "on"));
  await saving;
  await settleEditors();
  assert.equal(page.requests.length, 4,
    "the Save carried on down the list under whatever credential came next");
  assert.equal(page.nodes.get("upstream-clear-state").textContent, "",
    "the overtaken Save drew its answer over the clear");

  // Nothing stands, so a refresh renders afresh and reads every channel
  // again rather than drawing the answers the forget took.
  page.answer(async (path) => view(path.split("/").at(-2), "dry_run"));
  owner.refresh();
  await settleEditors();
  assert.equal(page.requests.length, 7, "reopening didn't read the new credential's answers");
  assert.equal(page.nodes.get("upstream-clear-mode").value, "dry_run");
  assert.match(page.nodes.get("upstream-clear-state").textContent, /^Dry run in all 3 channels\./);
});

test("`#3469` fold: history stops its recheck, a late press restarts none, and reopening reads again", async () => {
  const page = editorPage();
  page.deps.lookup("screen-settings").hidden = false;
  page.deps.lookup("settings-channel").value = "one";
  const owner = mountChannelHistory({
    ...page.deps,
    allChannelsChosen: () => false,
    knownChannel: () => ({ id: "one" }),
    cacheOpen: () => true,
  });
  const view = (messages, fields = {}) => ({ channel_id: "one", server_mode: "full", mode: "full",
    settable: true, messages, walking: true, complete: false, cycle_pages: 1,
    queue_position: 0, now_ms: Date.UTC(2026, 9, 27, 22, 0), ...fields });
  page.answer(async () => view(12400));
  owner.render();
  await settleEditors();
  assert.equal(page.requests.length, 1);
  assert.equal(page.timers.size, 1, "fixture: the queued channel armed no recheck");
  assert.equal([...page.timers.values()][0].ms, 5000);
  assert.match(page.nodes.get("channel-history-progress").textContent, /12,?400 messages/);

  // A press on the wire beside the timer: adopting it after the forget
  // would draw the old progress and schedule the recheck all over again.
  const press = delayed();
  page.answer(() => press.promise);
  const asking = owner.prioritize();
  await settleEditors();
  assert.equal(page.requests.length, 2, "fixture: the press isn't on the wire");
  owner.forget();
  assert.equal(page.timers.size, 0, "the recheck survived the forget");
  assert.deepStrictEqual([page.nodes.get("channel-history-state").textContent,
    page.nodes.get("channel-history-progress").textContent,
    page.nodes.get("channel-history-default").textContent,
    page.nodes.get("channel-history-mode").value,
    page.nodes.get("channel-history-prioritize").hidden],
    ["", "", "Server default", "default", true]);
  press.resolve(view(12400));
  await asking;
  await settleEditors();
  assert.equal(page.timers.size, 0, "a late press started the recheck again");
  assert.equal(page.nodes.get("channel-history-progress").textContent, "");
  page.expire();
  await settleEditors();
  assert.equal(page.requests.length, 2, "the forgotten box read something on a timer");

  page.answer(async () => view(300, { queue_position: undefined }));
  owner.refresh();
  await settleEditors();
  assert.equal(page.requests.length, 3, "reopening drew the old answer instead of reading");
  assert.match(page.nodes.get("channel-history-progress").textContent, /300 messages/);
});

test("`#3469` surfaces review: Restore's armed press goes with the credential, its answers stay named", async () => {
  const page = editorPage();
  const owner = mountAgentSettings(page.deps);
  owner.applyPrompt(promptView());
  await owner.restoreSystemPrompt();
  assert.equal(page.timers.size, 1, "fixture: Restore armed no confirmation");
  assert.equal(page.nodes.get("restore-voice-system-prompt").textContent, "Delete your copy?");
  assert.equal(page.nodes.get("restore-voice-system-prompt").className, "secondary armed");

  owner.forget();

  assert.equal(page.timers.size, 0, "the confirmation timer survived the forget");
  assert.deepStrictEqual([page.nodes.get("restore-voice-system-prompt").textContent,
    page.nodes.get("restore-voice-system-prompt").className],
    ["Restore the shipped prompt", "secondary"],
    "the button still asked for a second press the forget had disarmed");
  // The press the old credential armed, taken now: it arms afresh rather
  // than deleting the prompt, which is the whole point of disarming.
  page.answer(async () => { throw new Error("a disarmed press reached the server"); });
  await owner.restoreSystemPrompt();
  assert.equal(page.requests.length, 0,
    "a confirmation armed under the old credential deleted the prompt under the next one");
  assert.equal(page.nodes.get("restore-voice-system-prompt").textContent, "Delete your copy?",
    "fixture: the press didn't arm afresh, so it may have done nothing at all");
  // The answers stay, and the test says so rather than leaving anyone to
  // claim the boxes went too.
  assert.equal(page.nodes.get("voice-system-prompt").value, "My prompt");
  assert.equal(page.nodes.get("voice-instructions").value, "Keep it brief.");
});

/**
 * The channel box on one editor page (`#3469` surfaces follow-up). The list
 * and its adoption are the page's, so the fixture keeps the list the box
 * reads and records every adoption: a list adopted across a forget is the
 * channel list, the device cache and both pickers rebuilt from the old
 * credential's answer, which is exactly what these tests watch for.
 * `moveAt` makes the logged act of that name move the credential as it
 * runs, which is a capture nested inside it noticing another tab's
 * replacement and forgetting (`#3469` delta): adopting a list fills
 * the reading picker, and Documents captures behind that fill.
 */
function channelBox({ channels = [], hidden = [], providers = new Map(), selected = "", moveAt = null } = {}) {
  const page = editorPage();
  const state = { channels, hidden, selected };
  const adopted = [];
  const log = [];
  const note = (name) => { log.push(name); if (name === moveAt) page.moveCredential(); };
  const owner = mountChannelSettings({
    ...page.deps,
    directory: {
      channels: () => state.channels,
      hidden: () => state.hidden,
      providers: () => providers,
      known: (id) => state.channels.find((one) => String(one.id) === String(id)) || null,
      providerOf: (id) => {
        const channel = state.channels.find((one) => String(one.id) === String(id));
        return (channel && providers.get(channel.provider)) || null;
      },
      capabilities: () => ({ upstreamClear: false }),
      registrationSupported: () => false,
      discoverySupported: () => false,
      replaceChannel: (updated) => {
        state.channels = state.channels.map((one) => (String(one.id) === String(updated.id) ? updated : one));
      },
    },
    allChannels: "__all__",
    undescribedService: "Not connected",
    tokenScope: () => "write",
    selectedChannelId: () => state.selected,
    serviceLabel: (key) => providers.get(key)?.name || key,
    chatServiceName: () => "the chat service",
    channelName: (channel) => channel.alias || channel.label,
    pickerName: (name) => name,
    browser: () => ({
      reset: () => log.push("browse-reset"), giveUp() {},
      forget: (id) => log.push(`browse-forget ${id}`), render: () => log.push("browse-render"),
    }),
    // The box's three reads, logged: each captures afresh in the page,
    // so one running behind a forget reads under the replacement.
    upstream: () => ({ render: () => note("upstream") }),
    history: () => ({ render: () => note("history") }),
    identities: () => ({ render: () => note("identities") }),
    folds: () => ({ renderAll() {} }),
    adoptChannelList: (payload) => {
      adopted.push(payload);
      if (Array.isArray(payload?.channels)) state.channels = payload.channels;
      if (Array.isArray(payload?.hidden_channels)) state.hidden = payload.hidden_channels;
      note("adopt");
    },
    changeSelectedChannel: async () => { log.push("change-selected"); },
    forgetChannelScopes: () => log.push("forget-scopes"),
    saveCacheChannels() {},
    fillReadingSelect: () => note("fill-reading"),
    restateChannelSeam: () => log.push("seam"),
    pickerHidden: { hidden: () => false, set: (id, on) => log.push(`hide ${id} ${on}`) },
  });
  return { page, owner, state, adopted, log };
}

const channel = (id, label, fields = {}) => ({ id, label, added: true, writable: true, ...fields });
/** What the client throws where no answer came back whole: the add may still have landed. */
const lostAnswer = () => Object.assign(new Error("the connection failed"), { network: true });

test("`#3469` surfaces follow-up: an answered add on the wire adopts nothing across a forget, and the form still adds afresh", async () => {
  const box = channelBox({ channels: [channel("C1", "One")], selected: "C1" });
  box.page.deps.lookup("new-channel-id").value = "C2";
  box.page.deps.lookup("new-channel-label").value = "Two";
  // Held here, which is the position a real answer is in when a forget
  // lands in the microtask after the client's last check: the list arrives
  // whole, and only the box's own generation can keep it off the clear.
  const add = delayed();
  box.page.answer(() => add.promise);
  const adding = box.owner.addChannel();
  await settleEditors();
  assert.deepStrictEqual(box.page.requests.map(({ path, options }) => `${options.method} ${path}`),
    ["POST /api/v1/channels"], "fixture: the add isn't on the wire");
  assert.match(box.page.nodes.get("add-channel-state").textContent, /Checking/,
    "fixture: the box isn't saying the add is travelling");

  box.owner.forget();
  assert.equal(box.page.nodes.get("add-channel-state").textContent, "",
    "the forget left a travelling add's line standing for good");
  add.resolve({ channel: channel("C2", "Two"), channels: [channel("C1", "One"), channel("C2", "Two")] });
  await adding;
  await settleEditors();
  assert.deepStrictEqual(box.adopted, [],
    "an add answered across the forget adopted the old credential's channel list");
  assert.deepStrictEqual(box.state.channels.map(({ id }) => id), ["C1"]);
  assert.deepStrictEqual(box.log, [], "a forgotten add cleared a hide or redrew the picker");
  assert.equal(box.page.nodes.get("add-channel-state").textContent, "",
    "a forgotten add wrote its Added sentence over the clear");

  // The typed form is the reader's, and it still works under the next token.
  box.page.answer(async () => ({ channel: channel("C2", "Two"),
    channels: [channel("C1", "One"), channel("C2", "Two")] }));
  await box.owner.addChannel();
  assert.equal(box.adopted.length, 1, "the box didn't add again after the forget");
  assert.match(box.page.nodes.get("add-channel-state").textContent, /^Added\. "Two"/);
});

test("`#3469` surfaces follow-up: a lost answer's re-read never goes, and never lands, across a forget", async () => {
  // The forget between the two requests. The catch used to swallow whatever
  // the POST threw and read the list anyway, so a token another tab swapped
  // while the add travelled got a fresh list read under the unproven
  // replacement, and the pickers rebuilt from it.
  const between = channelBox({ channels: [channel("C1", "One")], selected: "C1" });
  between.page.deps.lookup("new-channel-id").value = "C2";
  between.page.deps.lookup("new-channel-label").value = "Two";
  const post = delayed();
  between.page.answer((_path, options) => (options.method === "POST"
    ? post.promise
    : Promise.resolve({ channels: [channel("C1", "One"), channel("C2", "Two")] })));
  const adding = between.owner.addChannel();
  await settleEditors();
  between.owner.forget();
  post.reject(lostAnswer());
  await adding;
  await settleEditors();
  assert.deepStrictEqual(between.page.requests.map(({ options }) => options.method), ["POST"],
    "a forgotten add read the channel list under whatever credential came next");
  assert.deepStrictEqual(between.adopted, []);
  assert.equal(between.page.nodes.get("add-channel-state").textContent, "",
    "a forgotten add wrote its failure sentence over the clear");

  // And the forget while the re-read itself is on the wire, on both endings:
  // an answered list is nobody's to adopt, and a refused one still had the
  // failure sentence to write under it.
  for (const ending of ["answered", "refused"]) {
    const box = channelBox({ channels: [channel("C1", "One")], selected: "C1" });
    box.page.deps.lookup("new-channel-id").value = "C2";
    box.page.deps.lookup("new-channel-label").value = "Two";
    const reread = delayed();
    box.page.answer((_path, options) => (options.method === "POST"
      ? Promise.reject(lostAnswer())
      : reread.promise));
    const settled = box.owner.addChannel();
    await settleEditors();
    assert.deepStrictEqual(box.page.requests.map(({ path, options }) => `${options.method} ${path}`),
      ["POST /api/v1/channels", "GET /api/v1/channels"],
      `fixture: the ${ending} re-read isn't on the wire`);
    box.owner.forget();
    if (ending === "answered") {
      reread.resolve({ channels: [channel("C1", "One"), channel("C2", "Two")] });
    } else {
      reread.reject(lostAnswer());
    }
    await settled;
    await settleEditors();
    assert.deepStrictEqual(box.adopted, [],
      `${ending}: a re-read on the wire adopted its list across the forget`);
    assert.deepStrictEqual(box.state.channels.map(({ id }) => id), ["C1"], `${ending}: the list moved`);
    assert.deepStrictEqual(box.log, [], `${ending}: a forgotten re-read cleared a hide`);
    assert.equal(box.page.nodes.get("add-channel-state").textContent, "",
      `${ending}: a re-read on the wire said something over the clear`);
  }
});

test("`#3469` surfaces follow-up: Remove, Put back and a rename adopt nothing and say nothing across a forget", async () => {
  await withEditorDocument(async () => {
    for (const ending of ["answered", "refused"]) {
      const box = channelBox({ channels: [channel("C1", "One"), channel("C2", "Two")], selected: "C1" });
      box.page.deps.lookup("settings-channel").value = "C1";
      const remove = delayed();
      box.page.answer(() => remove.promise);
      const removing = box.owner.removeChannel();
      await settleEditors();
      assert.deepStrictEqual(box.page.requests.map(({ path, options }) => `${options.method} ${path}`),
        ["DELETE /api/v1/channels/C1"], `fixture: the ${ending} Remove isn't on the wire`);
      box.owner.forget();
      if (ending === "answered") remove.resolve({ channels: [channel("C2", "Two")] });
      else remove.reject(new Error("the credential changed"));
      await removing;
      await settleEditors();
      assert.deepStrictEqual(box.adopted, [],
        `${ending}: a Remove on the wire adopted its list across the forget`);
      assert.deepStrictEqual(box.log, [],
        `${ending}: a forgotten Remove forgot scopes, moved Browse or read another channel`);
      assert.equal(box.page.nodes.get("remove-channel-state").textContent, "",
        `${ending}: a Remove on the wire said something over the clear`);
    }

    // Put back is reached the way the reader reaches it: its own button in
    // the removed list, since that's the box's only way in.
    for (const ending of ["answered", "refused"]) {
      const box = channelBox({ channels: [channel("C1", "One")],
        hidden: [channel("C9", "Nine", { added: false })], selected: "C1" });
      box.owner.renderHiddenChannels();
      const putBack = box.page.nodes.get("hidden-channel-list").children[0].children[1];
      assert.equal(putBack.textContent, "Put back", "fixture: the removed list drew no Put back");
      const held = delayed();
      box.page.answer(() => held.promise);
      putBack.listeners.click();
      await settleEditors();
      assert.deepStrictEqual(box.page.requests.map(({ path, options }) => `${options.method} ${path}`),
        ["DELETE /api/v1/channels/C9/hidden"], `fixture: the ${ending} Put back isn't on the wire`);
      box.owner.forget();
      if (ending === "answered") {
        held.resolve({ channels: [channel("C1", "One"), channel("C9", "Nine")], hidden_channels: [] });
      } else {
        held.reject(new Error("the credential changed"));
      }
      await settleEditors();
      assert.deepStrictEqual(box.adopted, [],
        `${ending}: a Put back on the wire adopted its list across the forget`);
      assert.deepStrictEqual(box.log, [], `${ending}: a forgotten Put back cleared a hide`);
      assert.equal(box.page.nodes.get("remove-channel-state").textContent, "",
        `${ending}: a Put back on the wire said something over the clear`);
    }

    // The rename shares the shape without a list to adopt: the answer
    // replaces the channel and saves it to the device cache.
    const box = channelBox({ channels: [channel("C1", "One")], selected: "C1" });
    box.page.deps.lookup("settings-channel").value = "C1";
    box.page.deps.lookup("channel-alias").value = "Mine";
    const rename = delayed();
    box.page.answer(() => rename.promise);
    const saving = box.owner.saveAlias();
    await settleEditors();
    assert.equal(box.page.requests.length, 1, "fixture: the rename isn't on the wire");
    box.owner.forget();
    rename.resolve({ channel: channel("C1", "One", { alias: "Mine" }) });
    await saving;
    assert.equal(box.state.channels[0].alias, undefined,
      "a rename on the wire replaced the channel across the forget");
    assert.deepStrictEqual(box.page.statuses, [], "a forgotten rename announced itself");

    // A refusal the forget overtook is the forget's news, not a banner: the
    // client's own check already passed, so nothing marks this one stale.
    const clear = delayed();
    box.page.answer(() => clear.promise);
    const clearing = box.owner.clearChannelAlias();
    await settleEditors();
    box.owner.forget();
    clear.reject(new Error("HTTP 500: the server stopped"));
    await clearing;
    assert.deepStrictEqual(box.page.statuses, []);
  });
});

test("`#3469` surfaces follow-up: switching service during an add costs the list nothing, unlike Browse", async () => {
  await withEditorDocument(async () => {
    // Browse's counter is its reset, which a service switch moves too, so
    // an add answered after one adopts no list there. This box's is the
    // credential's alone, because the list these answers carry is the
    // server's whole list under the same token whichever service Settings
    // is showing, and the request named its own service when it left.
    const services = new Map([
      ["first", { key: "first", name: "First Chat", channel_registration_supported: false,
        channel_discovery_supported: false, upstream_clear_supported: false }],
      ["second", { key: "second", name: "Second Chat", channel_registration_supported: false,
        channel_discovery_supported: false, upstream_clear_supported: false }],
    ]);
    const box = channelBox({ channels: [channel("C1", "One", { provider: "first" }),
      channel("C2", "Two", { provider: "second" })], providers: services, selected: "C1" });
    box.owner.fillServiceSelect();
    assert.equal(box.owner.service(), "first", "fixture: Settings isn't on the first service");
    box.page.deps.lookup("new-channel-id").value = "C3";
    box.page.deps.lookup("new-channel-label").value = "Three";
    const add = delayed();
    box.page.answer(() => add.promise);
    const adding = box.owner.addChannel();
    await settleEditors();
    assert.equal(box.page.requests[0].options.body.provider, "first",
      "fixture: the add didn't name the service it was made for");

    box.owner.chooseSettingsService("second");
    assert.equal(box.owner.service(), "second", "fixture: the reader didn't move");
    add.resolve({ channel: channel("C3", "Three", { provider: "first" }),
      channels: [channel("C1", "One", { provider: "first" }), channel("C2", "Two", { provider: "second" }),
        channel("C3", "Three", { provider: "first" })] });
    await adding;
    await settleEditors();
    assert.equal(box.adopted.length, 1,
      "a service switch threw away a list the same credential had just been handed");
    assert.ok(box.log.includes("hide C3 false"), "a stale hide kept the channel just added under Hidden");
    // What the switch does cost, said rather than hidden: the answered add
    // points Settings at its channel, as it always has, so Settings comes
    // back to the service the add was made for.
    assert.deepStrictEqual([box.owner.service(), box.page.nodes.get("settings-channel").value],
      ["first", "C3"]);
    assert.match(box.page.nodes.get("add-channel-state").textContent, /^Added\. "Three"/);

    // The lost answer's re-read is the server's whole list too, with no
    // service in it, so a switch in either gap changes nothing for it.
    box.page.deps.lookup("new-channel-id").value = "C4";
    box.page.deps.lookup("new-channel-label").value = "Four";
    const reread = delayed();
    box.page.answer((_path, options) => (options.method === "POST"
      ? Promise.reject(lostAnswer())
      : reread.promise));
    const settling = box.owner.addChannel();
    await settleEditors();
    assert.equal(box.page.requests.at(-1).options.method, "GET", "fixture: no re-read is travelling");
    box.owner.chooseSettingsService("second");
    reread.resolve({ channels: [...box.state.channels, channel("C4", "Four", { provider: "first" })] });
    await settling;
    assert.equal(box.adopted.length, 2, "a service switch threw away the re-read list");
    assert.match(box.page.nodes.get("add-channel-state").textContent, /^Added\. "Four"/);
  });
});

test("`#3469` surfaces follow-up: the cache box's erase question goes with the credential, its answer stays", async () => {
  const page = editorPage();
  const owner = mountServerCache({ ...page.deps, renderFolds() {}, renderHistory() {} });
  const status = (fields = {}) => ({ available: true, bytes: 3 * 1024 * 1024, messages: 1200,
    channels: 3, oldest_covered: "2026-08-10T12:00:00Z", max_days: 14, max_megabytes: 256, ...fields });
  owner.apply(status());
  owner.ask("erase");
  assert.equal(page.nodes.get("message-cache-confirm").hidden, false,
    "fixture: no question stands");
  assert.equal(page.nodes.get("message-cache-erase").hidden, true);

  // The recovery that follows a forget can fail offline, and client-config
  // is what used to take this question down. Until one applied, the reader
  // could still answer it under a token nothing had proved.
  owner.forget();

  assert.deepStrictEqual([page.nodes.get("message-cache-confirm").hidden,
    page.nodes.get("message-cache-erase").hidden], [true, false],
    "the destructive question stood over the clear");
  page.answer(async () => { throw new Error("a disarmed question reached the server"); });
  await owner.answer(true);
  assert.equal(page.requests.length, 0,
    "a question asked under the old credential erased the cache under the next one");
  // The status itself stays, as the forget's comment names it: several of
  // these boxes redraw from client-config, and what a deployment fact is
  // isn't this question's to settle.
  assert.equal(owner.open(), true);
  assert.match(page.nodes.get("message-cache-state").textContent, /1,?200/);

  // Disarmed, not disabled: asking afresh still erases.
  page.answer(async () => status({ messages: 0, channels: 0, bytes: 0 }));
  owner.ask("erase");
  assert.equal(page.nodes.get("message-cache-confirm").hidden, false,
    "fixture: Erase didn't ask afresh");
  await owner.answer(true);
  assert.deepStrictEqual(page.requests.map(({ path, options }) => `${options.method} ${path}`),
    ["DELETE /api/v1/message-cache"]);
  assert.match(page.nodes.get("message-cache-state").textContent, /^Erased\./);

  // Nothing asked, nothing to take down.
  owner.forget();
  assert.equal(page.nodes.get("message-cache-confirm").hidden, true);
});

test("`#3469`: the noise, agent, prefix and cache boxes apply nothing and word nothing for a credential that went", async () => {
  const stale = () => Object.assign(new Error("stale credential"), { credentialStale: true });
  // Noise. A swap behind the client's last check let the continuation
  // apply the old list, say Added and re-read the channel; a stale
  // error reached the guard instead of ending here.
  {
    const page = editorPage();
    const owner = mountNoiseRules(page.deps);
    owner.apply({ rules: [], matching: "exactly" });
    page.deps.lookup("noise-rule-new").value = "Working…";
    const held = delayed();
    page.answer(() => held.promise);
    const adding = owner.add();
    page.moveCredential();
    held.resolve({ rules: ["Working…"], matching: "exactly" });
    await adding;
    assert.deepStrictEqual([page.nodes.get("noise-rule-new").value, page.statuses, page.reloads,
      page.nodes.get("noise-rule-list").children.length], ["Working…", [], [], 0],
      "the old rules landed, or the typed rule went with them");
    const failed = delayed();
    page.answer(() => failed.promise);
    const again = owner.add();
    page.moveCredential();
    failed.reject(stale());
    await again;
    assert.equal(page.nodes.get("noise-rule-new").value, "Working…");
  }
  // The prefix and the prompt keep the reader's typed words, say no
  // Saved, and give their saving flags back.
  {
    const page = editorPage();
    const prefix = mountAgentPrefix(page.deps);
    prefix.apply(prefixView("[a] "));
    page.nodes.get("voice-post-prefix").value = "[typed] ";
    const held = delayed();
    page.answer(() => held.promise);
    const saving = prefix.save(false);
    page.moveCredential();
    held.resolve(prefixView("[stored] "));
    await saving;
    assert.deepStrictEqual([page.nodes.get("voice-post-prefix").value, page.statuses],
      ["[typed] ", []], "the old prefix landed over the clear");
    assert.equal(page.nodes.get("save-voice-post-prefix").disabled, false,
      "the replacement's box stood disabled behind a dead save");

    const agent = mountAgentSettings(page.deps);
    agent.applyPrompt(promptView());
    page.nodes.get("voice-instructions").value = "Typed instructions";
    const prompt = delayed();
    page.answer(() => prompt.promise);
    const savingPrompt = agent.savePrompt("instructions", "Typed instructions");
    page.moveCredential();
    prompt.resolve(promptView({ instructions: "The old stored copy" }));
    await savingPrompt;
    assert.deepStrictEqual([page.nodes.get("voice-instructions").value, page.statuses],
      ["Typed instructions", []], "the old prompt refilled the boxes");

    // And a stale error is nobody's failure to word.
    agent.applySendSetting({ ask_before_send: true, changeable: true });
    page.nodes.get("voice-ask-before-send").checked = false;
    const failed = delayed();
    page.answer(() => failed.promise);
    const switching = agent.saveSendSetting();
    page.moveCredential();
    failed.reject(stale());
    await switching;
    assert.deepStrictEqual(page.statuses, [], "a stale error was worded over the cleared page");
    assert.equal(page.nodes.get("voice-ask-before-send").checked, true);
  }
  // The cache box: an erase that lost its credential says neither
  // Erased nor unconfirmed, and the status it already held stays the
  // named residual it was.
  {
    const page = editorPage();
    const owner = mountServerCache({ ...page.deps, renderFolds() {}, renderHistory() {} });
    const status = (fields = {}) => ({ available: true, bytes: 3 * 1024 * 1024, messages: 1200,
      channels: 3, oldest_covered: "2026-08-10T12:00:00Z", max_days: 14, max_megabytes: 256, ...fields });
    owner.apply(status());
    owner.ask("erase");
    const held = delayed();
    page.answer(() => held.promise);
    const erasing = owner.answer(true);
    page.moveCredential();
    held.resolve(status({ messages: 0, channels: 0, bytes: 0 }));
    await erasing;
    assert.match(page.nodes.get("message-cache-state").textContent, /1,?200/);
    assert.doesNotMatch(page.nodes.get("message-cache-state").textContent, /Erased/);
    assert.equal(page.nodes.get("message-cache-erase").disabled, false);
  }
});

test("`#3469` delta: a forget nested in adopting a list, a fill or the box stops what follows it", async () => {
  await withEditorDocument(async () => {
    const boxReads = (box) => box.log.filter((one) => ["upstream", "history", "identities"].includes(one));
    const addForm = (box) => {
      box.page.deps.lookup("new-channel-id").value = "C2";
      box.page.deps.lookup("new-channel-label").value = "Two";
    };
    const typed = (box) => [box.page.nodes.get("new-channel-id").value,
      box.page.nodes.get("new-channel-label").value];
    const answered = async () => ({ channel: channel("C2", "Two"),
      channels: [channel("C1", "One"), channel("C2", "Two")] });

    // Whole first: the box really reads behind an adoption here, and
    // the form really clears, so the negatives have something to stop.
    {
      const box = channelBox({ channels: [channel("C1", "One")], selected: "C1" });
      addForm(box);
      box.page.answer(answered);
      await box.owner.addChannel();
      assert.deepStrictEqual(boxReads(box), ["upstream", "history", "identities"],
        "fixture: an answered add didn't read the box");
      assert.deepStrictEqual(typed(box), ["", ""], "fixture: the form didn't clear");
      assert.match(box.page.nodes.get("add-channel-state").textContent, /^Added\./);
    }

    // The credential goes inside the adoption. The point and the box
    // behind it capture afresh, which is what validated the
    // replacement; the add's own capture is asked again instead. The
    // travelling line stays in the fixture, because only the page's
    // whole forget clears it — what mustn't appear is Added.
    {
      const box = channelBox({ channels: [channel("C1", "One")], selected: "C1", moveAt: "adopt" });
      addForm(box);
      box.page.answer(answered);
      await box.owner.addChannel();
      assert.equal(box.adopted.length, 1, "fixture: nothing was adopted, so nothing nested");
      assert.deepStrictEqual(boxReads(box), [],
        "the box read three boxes under a replacement nothing had proved");
      assert.deepStrictEqual(typed(box), ["C2", "Two"], "the reader's typed words went with the clear");
      assert.doesNotMatch(box.page.nodes.get("add-channel-state").textContent, /Added/,
        "an Added sentence landed over the clear");
    }

    // Inside the box itself: its own check stops the later reads, and
    // the add's stops the form clear and the sentence behind them.
    {
      const box = channelBox({ channels: [channel("C1", "One")], selected: "C1", moveAt: "upstream" });
      addForm(box);
      box.page.answer(answered);
      await box.owner.addChannel();
      assert.deepStrictEqual(boxReads(box), ["upstream"],
        "fixture: the forget didn't land inside the box, or it read on");
      assert.deepStrictEqual(typed(box), ["C2", "Two"]);
      assert.doesNotMatch(box.page.nodes.get("add-channel-state").textContent, /Added/);
    }

    // A lost add that turns out to be there draws the picker a second
    // time, and that fill is the capture-capable call on this path.
    {
      const box = channelBox({ channels: [channel("C1", "One")], selected: "C1", moveAt: "fill-reading" });
      addForm(box);
      box.page.answer((_path, options) => (options.method === "POST"
        ? Promise.reject(lostAnswer())
        : Promise.resolve({ channels: [channel("C1", "One"), channel("C2", "Two")] })));
      await box.owner.addChannel();
      assert.ok(box.log.includes("fill-reading"), "fixture: the second fill never ran");
      assert.deepStrictEqual(boxReads(box), [], "the box read behind the second fill's forget");
      assert.doesNotMatch(box.page.nodes.get("add-channel-state").textContent, /Added/);
    }

    // Remove: Browse's rows and the box are both behind the adoption,
    // and the old check sat behind the box already reading.
    {
      const box = channelBox({ channels: [channel("C1", "One"), channel("C2", "Two")],
        selected: "C1", moveAt: "adopt" });
      box.page.deps.lookup("settings-channel").value = "C1";
      box.page.answer(async () => ({ channels: [channel("C2", "Two")] }));
      await box.owner.removeChannel();
      assert.equal(box.adopted.length, 1, "fixture: Remove adopted nothing");
      assert.deepStrictEqual(box.log.filter((one) => one.startsWith("browse-")), [],
        "Browse forgot and redrew its rows behind the clear");
      assert.deepStrictEqual(boxReads(box), []);
      assert.equal(box.page.nodes.get("remove-channel-state").textContent, "",
        "a Removed sentence landed over the clear");
    }

    // Put back, through its own button, as the reader reaches it.
    {
      const box = channelBox({ channels: [channel("C1", "One")],
        hidden: [channel("C9", "Nine", { added: false })], selected: "C1", moveAt: "adopt" });
      box.owner.renderHiddenChannels();
      const putBack = box.page.nodes.get("hidden-channel-list").children[0].children[1];
      assert.equal(putBack.textContent, "Put back", "fixture: the removed list drew no Put back");
      box.page.answer(async () => ({ channels: [channel("C1", "One"), channel("C9", "Nine")],
        hidden_channels: [] }));
      putBack.listeners.click();
      await settleEditors();
      assert.equal(box.adopted.length, 1, "fixture: Put back adopted nothing");
      assert.deepStrictEqual(boxReads(box), []);
      assert.equal(box.page.nodes.get("remove-channel-state").textContent, "");
      assert.ok(!box.log.includes("change-selected"), "the moved selection was read under the replacement");
    }

    // The rename adopts no list, and its fill opens the same gap: the
    // box behind it, the seam and the Saved line all stand down. The
    // box's own flip stops the seam and the line on its own.
    for (const moveAt of ["fill-reading", "upstream"]) {
      const box = channelBox({ channels: [channel("C1", "One")], selected: "C1", moveAt });
      box.page.deps.lookup("settings-channel").value = "C1";
      box.page.deps.lookup("channel-alias").value = "Mine";
      box.page.answer(async () => ({ channel: channel("C1", "One", { alias: "Mine" }) }));
      await box.owner.saveAlias();
      assert.ok(box.log.includes(moveAt), `fixture: ${moveAt} never ran`);
      if (moveAt === "fill-reading") assert.deepStrictEqual(boxReads(box), [], "the box read behind the fill");
      assert.ok(!box.log.includes("seam"), `${moveAt}: the seam was restated over the clear`);
      assert.deepStrictEqual(box.page.statuses, [], `${moveAt}: a rename announced itself over the clear`);
    }
  });
});
