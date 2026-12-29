// The app page's tests: system messages — the toggle that shows this server's own
// infrastructure where it stands, and the third read state it carries.
//
// One feature's file of the suite tests/js/voice_page.test.mjs runs, against the fixture in
// ./fixture.mjs. Run with the rest of the suite, or alone: node --test tests/js/page/system-messages.mjs.

import assert from "node:assert/strict";

import { CHANNEL, CSS_CODE, HTML_CODE, OWN, atBottomOf, atTheHead, cardRow, cycleView, deliver,
  doneButton, forwardTimeline, headerCard, inReadingMode, json, longMessage, manyThreads,
  messageCacheStatus, message, newPage, openPicker, pickThread, pinnedIds, pickerNote,
  pickerPinnedToggle, pickerPopup, pickerRowIds, pickerRows, pollOnce,
  press, pressHere, readAloudMessages, readModeTo, relayed, reloadWith, reopenedChannel,
  replyAndSend, rowWithId, savedCache, search, selectedId, setReadNew, showDiscord, showPinned,
  sourceConstant, shownIds, signIn, speakRelay, sseMessage, sseSettings, startTalking, tallChannel,
  tapPin, test, threadBadge, throughHere, twoColumns, unreadChip, OTHER_CHANNEL, cardIds,
  changeChannelTo, inTwoColumns, jumpSaysArrived, jumpShown, scrollToGap, sideIds, threadsHistory,
  bookmarkAt, bookmarkRow, delayedReply, pinChip, pinItem, readChannel, replyButton, rowMoreButton,
  serveByChannel, SCRIPT, chooseMode, nameTranscriptDay, offline, openTranscriptDay, savedUiState,
  storedPin, untilDeepLink } from "./fixture.mjs";

// --- `#3469 system-messages-page` ----------------------------------------------------------------
//
// The server alone classes its own infrastructure and stamps it (`#3468`); the fixture now
// serves that stamp the way the server does, so a test here seeds a stamped thread and the
// fake server decides what each read gets. Hidden is the default and the server simply
// doesn't send the thread, which is why showing it has to be a real refetch rather than an
// unhiding — several tests below turn on exactly that, and they'd pass vacuously against a
// fixture that handed the rows over either way.
//
// Shown, the traffic carries no read state. It isn't read, so Fold read leaves it standing
// and nothing dims it, and it isn't unread, so no count, sweep or unread key wants it. Both
// halves need saying in each place, because the page used to read "not to do" as "read" and
// most of these surfaces asked one question or the other.

const KEY = "vibe-talk.voice.show-system-messages";
const STAMP = { kind: "glossary_definitions", source: "title" };
const WEEKLY = "spaces/A/threads/weekly";
const LIVE_HIDDEN_CLOSE_MS = sourceConstant("LIVE_HIDDEN_CLOSE_MS");
const SETTINGS_SYNC_MS = sourceConstant("SETTINGS_SYNC_MS");
const SETTINGS_REREAD_PASSES = sourceConstant("SETTINGS_REREAD_PASSES");

/** The weekly glossary thread between two ordinary messages, its root from vibe-talk's own account. */
function weeklyData() {
  const record = { id: WEEKLY, root_message_id: "9102", is_root: true, reply_count: 2,
    reply_count_exact: true, system: STAMP };
  const messages = [
    message({ id: "9101", content: "main channel announcement" }),
    message({ id: "9102", content: "vibe-talk glossary definitions, week of 2026-12-21",
      system: STAMP, thread: record, ...OWN }),
    message({ id: "9103", content: "kvm means the kernel virtual machine here",
      system: STAMP, thread: { ...record, is_root: false } }),
    message({ id: "9104", content: "perf means the profiler here",
      system: STAMP, thread: { ...record, is_root: false } }),
    message({ id: "9105", content: "the deploy finished cleanly" }),
  ];
  return { messages, threads: [{ id: WEEKLY, root: messages[1],
    title: "vibe-talk glossary definitions", reply_count: 2, reply_count_exact: true,
    updated_at: messages[3].timestamp, system: STAMP }] };
}

/** A threaded channel holding `data`, on a server that understands system messages. */
async function systemPage(data = weeklyData(), store = new Map(), arrange = null) {
  const page = newPage(store);
  page.threadingSupported = true;
  page.systemMessagesSupported = true;
  page.threads = data.threads;
  if (arrange) arrange(page, data);
  await signIn(page);
  await showDiscord(page, data.messages);
  return { page, data };
}

const shownPage = (data, arrange) =>
  systemPage(data, new Map([[KEY, "1"]]), arrange);

/** Move the switch the way a finger does, and let the reads it owes land. */
async function moveToggle(page, on) {
  await page.el("show-system-messages").setChecked(on);
  await page.settle();
  await page.settle();
}

/** The System chip a row or card wears, as `[hidden, words]`, or null where it has none. */
const systemChipOf = (row) => {
  const chip = row && row.descendants().find((node) => node.className === "system-chip");
  return chip ? [chip.hidden, chip.textContent] : null;
};

const flagged = (paths) => paths.filter((path) => path.includes("include_system"));

test("`#3469 system-messages-page`: the toggle on refetches with include_system=true, and the weekly thread stands where it was, marked and not dimmed", async () => {
  const { page } = await systemPage();
  // Off by default, and hidden by the server rather than by this page: the reads that
  // opened the channel didn't ask, so the thread isn't here to unhide.
  assert.equal(page.el("show-system-messages").checked, false, "the switch isn't off by default");
  assert.equal(page.el("show-system-messages").disabled, false, "a capable server left the switch dead");
  assert.deepStrictEqual(shownIds(page), ["9101", "9105"]);
  assert.deepStrictEqual(flagged(page.requests), [],
    "a read asked for system traffic while the switch was off");
  assert.equal(page.el("system-messages-unavailable").hidden, true);

  const reads = page.timelineCalls.length;
  await moveToggle(page, true);
  // A reset read, not a delta: covers drawn under one flag can't answer for the other.
  const sent = page.timelineCalls.slice(reads);
  assert.equal(sent.length, 1, `the toggle sent ${sent.length} timeline reads: ${sent}`);
  assert.match(sent[0], /reason=reset&include_system=true$/, "the refetch didn't ask for system traffic");
  // The stream starts fresh under the new flag too, with no cursor the other state drew.
  assert.match(page.streamOpens.at(-1).path, /\/stream\?include_system=true$/);
  assert.equal(page.streamOpens.at(-1).lastEventId, null, "the fresh stream resumed an old cursor");
  assert.ok(flagged(page.requests).some((path) => path.includes("/pins?include_system=true")),
    "the pins weren't read again under the flag");
  assert.equal(page.storage.get(KEY), "1", "the choice wasn't kept where the sync carries it");
  assert.equal(page.el("status").textContent, "system messages are shown where they stand.");

  assert.deepStrictEqual(shownIds(page), ["9101", "9102", "9103", "9104", "9105"],
    "the thread didn't come back whole, where it stands");
  for (const id of ["9102", "9103", "9104"]) {
    const row = rowWithId(page, id);
    assert.equal(row.getAttribute("data-system"), "true", `${id} isn't marked as system`);
    assert.deepStrictEqual(systemChipOf(row), [false, "System"], `${id} doesn't say System`);
    // Neither read nor noise, although the root comes from vibe-talk's own account: own-read
    // seeding it would grey it with no mark behind it.
    assert.equal(row.getAttribute("data-archived"), "false", `${id} was drawn read`);
    assert.equal(row.getAttribute("data-noise"), "false", `${id} was drawn as noise`);
    assert.equal(doneButton(row).hidden, true, `${id} still offers Done`);
  }
  assert.match(rowWithId(page, "9102").descendants()
    .find((node) => node.className === "system-chip").getAttribute("title"),
    /glossary_definitions/, "the chip's tooltip doesn't name the kind");
  // The ordinary neighbours keep their button and wear no chip, words included: a hidden
  // chip that still said System would talk out of turn wherever a facts line is read whole.
  for (const id of ["9101", "9105"]) {
    assert.equal(rowWithId(page, id).getAttribute("data-system"), "false");
    assert.deepStrictEqual(systemChipOf(rowWithId(page, id)), [true, ""]);
    assert.equal(doneButton(rowWithId(page, id)).hidden, false);
  }
  // And nothing dims it. The stylesheet has no opacity rule for system traffic at all, and
  // Extra dark's unread stripe excludes it, since not archived isn't unread here.
  const dimming = [...CSS_CODE.matchAll(/([^{}]+)\{([^{}]*)\}/g)]
    .filter(([, selector, body]) => selector.includes('data-system="true"') &&
      !selector.includes(':not([data-system="true"])') && /opacity|grayscale/.test(body));
  assert.deepStrictEqual(dimming.map(([, selector]) => selector.trim()), [],
    "a stylesheet rule dims system traffic, which already means read");
  assert.match(CSS_CODE, /:not\(\[data-archived="true"\]\):not\(\[data-system="true"\]\)/,
    "the unread stripe still takes a system row for unread");
});

test("`#3469 system-messages-page`: hiding purges the thread, the device cache never held it, and showing it again is a real refetch", async () => {
  const { page, data } = await shownPage();
  assert.deepStrictEqual(shownIds(page), ["9101", "9102", "9103", "9104", "9105"]);
  // The cache, while the thread is on screen: ordinary rows and nothing of the thread —
  // no rows, no summary, no cover for it, no dismissal. That's what makes showing it a
  // refetch by construction rather than by good intentions.
  const scope = () => savedCache(page).scopes[CHANNEL.id];
  assert.deepStrictEqual(scope().messages.map((m) => m.id), ["9101", "9105"],
    "a system row entered the device cache");
  assert.deepStrictEqual(scope().threads, [], "the system summary entered the device cache");
  assert.ok(!Object.keys(scope().views).some((key) => key.includes(WEEKLY)),
    "a cover alone makes the store claim it still knows the thread");
  assert.ok(!JSON.stringify(savedCache(page)).includes("glossary_definitions"),
    "something of the system thread is in the device cache");

  const reads = page.timelineCalls.length;
  await moveToggle(page, false);
  assert.deepStrictEqual(shownIds(page), ["9101", "9105"], "hiding left the thread standing");
  assert.deepStrictEqual(flagged(page.timelineCalls.slice(reads)), [],
    "the hiding read still asked for system traffic");
  assert.doesNotMatch(page.streamOpens.at(-1).path, /include_system/,
    "the stream went on carrying infrastructure");
  assert.equal(page.storage.get(KEY), "0");
  assert.equal(page.el("status").textContent, "system messages are hidden.");

  // Edited upstream while nobody could see it, and a definition added. Only a page that
  // really asks again can show either; one that kept the rows would show last week's words.
  data.messages[2].content = "kvm means the kernel-based virtual machine, corrected";
  data.messages.splice(4, 0, message({ id: "9106", content: "a definition that arrived meanwhile",
    system: STAMP, thread: { ...data.messages[2].thread }, timestamp: new Date(Date.parse(data.messages[3].timestamp) + 30000).toISOString() }));
  page.messages = data.messages;
  const again = page.timelineCalls.length;
  await moveToggle(page, true);
  assert.ok(page.timelineCalls.slice(again).every((path) => path.includes("include_system=true")) &&
    page.timelineCalls.length > again, "showing it again sent no flagged read");
  assert.ok(shownIds(page).includes("9106"), "the definition that arrived meanwhile isn't here");
  assert.match(rowWithId(page, "9103").text(), /kernel-based virtual machine, corrected/,
    "the page unhid the rows it had kept instead of reading them again");

  // A reload with the switch on: the saved list has no system rows in it, so its covers
  // claim stretches missing exactly what the reader asked for. The first read is a whole
  // flagged one, never a delta from a restored cursor.
  const reopened = reloadWith(page.storage, data.messages, (p) => {
    p.threadingSupported = true;
    p.systemMessagesSupported = true;
    p.threads = data.threads;
  });
  await reopenedChannel(reopened);
  await reopened.settle();
  assert.ok(shownIds(reopened).includes("9102"), "a reload with the switch on lost the thread");
  assert.ok(reopened.timelineCalls.length > 0 &&
    reopened.timelineCalls.every((path) => path.includes("include_system=true") && !path.includes("after=")),
    `the reopen trusted a restored cover: ${reopened.timelineCalls}`);
});

test("`#3469 system-messages-page`: hiding the thread the reader stands in returns them to the list they opened it from", async () => {
  const { page } = await shownPage();
  await pickThread(page, "main");
  await threadBadge(rowWithId(page, "9102")).click();
  await page.settle();
  assert.equal(page.el("thread-select").value, `thread:${WEEKLY}`, "fixture: the thread didn't open");
  await moveToggle(page, false);
  assert.equal(page.el("thread-select").value, "main",
    "the reader was left in a thread that no longer stands, or sent somewhere they didn't come from");
  assert.deepStrictEqual(shownIds(page), ["9101", "9105"]);
});

/**
 * Hold the timeline's next answers, each frozen as the channel stood when the read was
 * asked and handed over only on `release` — `answerInAMinute`'s shape in sync.mjs, for the
 * fixture's own server. Freezing matters: a hold that called the handler on release would
 * describe the channel after the toggle, and the test would prove nothing about a late one.
 */
function freezeTimeline(page) {
  const serve = page.timeline;
  const waiting = [];
  let armed = true;
  page.timeline = async (path, options) => {
    if (!armed) return serve(path, options);
    const asked = await serve(path, options);
    const frozen = await asked.text();
    return new Promise((resolve) => waiting.push(() =>
      resolve({ ok: asked.ok, status: asked.status, text: async () => frozen })));
  };
  return {
    waiting,
    release() {
      armed = false;
      for (const answer of waiting.splice(0)) answer();
    },
  };
}

test("`#3469 system-messages-page`: a late answer frozen before the toggle doesn't put hidden rows back, and its twin doesn't keep shown ones out", async () => {
  // Hiding. The poll is on the wire, flagged, with the whole thread in its answer; the
  // reader hides system messages while it travels. No older guard catches this, since a
  // toggle changes neither the channel nor the context, and the reset read queues behind
  // the poll rather than preempting it.
  const hiding = await shownPage();
  const held = freezeTimeline(hiding.page);
  const before = hiding.page.timelineCalls.length;
  await pollOnce(hiding.page);
  assert.equal(held.waiting.length, 1, "fixture: the poll wasn't held on the wire");
  assert.match(hiding.page.timelineCalls.at(-1), /reason=poll&include_system=true$/);
  await hiding.page.el("show-system-messages").setChecked(false);
  await hiding.page.settle();
  assert.deepStrictEqual(shownIds(hiding.page), ["9101", "9105"], "the purge didn't happen at once");
  held.release();
  await hiding.page.settle();
  await hiding.page.settle();
  await hiding.page.settle();
  assert.deepStrictEqual(shownIds(hiding.page), ["9101", "9105"],
    "the late answer put the hidden thread back");
  // The client discarded it and asked the same poll again, unflagged, before the reset.
  assert.deepStrictEqual(hiding.page.timelineCalls.slice(before).map((path) =>
    path.replace(/^.*reason=/, "")), ["poll&include_system=true", "poll", "reset"],
    "the overtaken read wasn't re-issued under the state now standing");

  // Showing, the same shape the other way: an unflagged answer landing late would claim a
  // stretch complete without exactly the rows the reader just asked for.
  const showing = await systemPage();
  const late = freezeTimeline(showing.page);
  const sent = showing.page.timelineCalls.length;
  await pollOnce(showing.page);
  assert.equal(late.waiting.length, 1, "fixture: the poll wasn't held on the wire");
  await showing.page.el("show-system-messages").setChecked(true);
  await showing.page.settle();
  late.release();
  await showing.page.settle();
  await showing.page.settle();
  await showing.page.settle();
  assert.deepStrictEqual(shownIds(showing.page), ["9101", "9102", "9103", "9104", "9105"],
    "the late unflagged answer kept the thread out");
  assert.deepStrictEqual(showing.page.timelineCalls.slice(sent).map((path) =>
    path.replace(/^.*reason=/, "")),
    ["poll", "poll&include_system=true", "reset&include_system=true"]);
});

test("`#3469` review: a revoked token takes its rows with it, even when the toggle overtook the poll and the connection then drops", async () => {
  // The epoch loop alone can't fix this. The poll the toggle overtook reports no failure
  // at all, so nothing downstream was ever going to clear the screen, and the reset's
  // dropped connection labelled the revoked token's rows offline. The refusal ends the
  // credential's read centrally instead, cache and screen together.
  const { page } = await shownPage();
  await page.settle();
  assert.ok(savedCache(page), "fixture: the device cache holds nothing to drop");
  let release;
  let first = true;
  page.timeline = () => {
    if (first) {
      first = false;
      return new Promise((resolve) => { release = resolve; });
    }
    throw new TypeError("Failed to fetch");
  };
  const before = page.timelineCalls.length;
  await pollOnce(page);
  assert.match(page.timelineCalls.at(-1), /reason=poll&include_system=true$/,
    "fixture: the held poll didn't go out flagged");
  await page.el("show-system-messages").setChecked(false);
  await page.settle();
  release(json(401, { error: "unauthenticated", detail: "the token is gone" }));
  await page.settle();
  await page.settle();
  await page.settle();
  assert.deepStrictEqual(shownIds(page), [],
    "rows a revoked token read stood on screen after the connection dropped");
  assert.equal(savedCache(page), null, "the device cache kept what the token read");
  assert.notEqual(page.el("channel-freshness").getAttribute("data-state"), "offline",
    "the reset's dropped connection called the cleared screen offline");
  assert.deepStrictEqual(page.timelineCalls.slice(before).map((path) =>
    path.replace(/^.*reason=/, "")), ["poll&include_system=true"],
    "the refused poll, or the reset queued behind it, went out with the refused token");
});

test("`#3469` review: a synced toggle reads an open Pinned filter again, and a closed one still waits", async () => {
  // The reader's own toggle can't strand this popup, since reaching Settings closes it.
  // Another device's can: every picker state was replaced and none refetched, so the
  // filter said "No pinned threads" until the reader reopened it. An ordinary pin beside
  // the weekly one is what tells a correct empty filter from a stranded one.
  const data = weeklyData();
  const real = { id: "spaces/A/threads/real", root_message_id: "9106", is_root: true,
    reply_count: 1, reply_count_exact: true };
  data.messages.push(
    message({ id: "9106", content: "a real question", thread: real }),
    message({ id: "9107", content: "a held answer", thread: { ...real, is_root: false } }));
  data.threads.push({ id: real.id, root: data.messages.at(-2), title: "A real question",
    reply_count: 1, reply_count_exact: true, updated_at: data.messages.at(-1).timestamp });
  const { page } = await systemPage(data, new Map(), (p) => {
    p.clientSettingsSupported = true;
    p.threadPinRecords.set(WEEKLY, { pinned: true, updated_ms: p.clock() - 3600000 });
    p.threadPinRecords.set(real.id, { pinned: true, updated_ms: p.clock() - 3600000 });
  });
  await page.settle();
  await openPicker(page);
  await pickerPinnedToggle(page).click();
  await page.settle();
  assert.deepStrictEqual(pickerRowIds(page), [real.id],
    "fixture: the open filter doesn't stand on the ordinary thread alone");

  const synced = async (value, at) => {
    await deliver(page, page.stream(),
      sseSettings([{ key: KEY, value, updated_ms: at }]));
    await page.settle();
    await page.settle();
  };
  let calls = page.pinnedThreadsCalls.length;
  await synced("1", 1800000000000);
  assert.equal(pickerPopup(page).hidden, false, "the synced toggle closed the popup");
  assert.deepStrictEqual(pickerRowIds(page), [WEEKLY, real.id],
    "the open filter didn't read the weekly thread in");
  assert.equal(pickerNote(page), "", "the filter still says there are no pinned threads");
  assert.equal(page.pinnedThreadsCalls.length, calls + 1,
    `showing read the pinned route ${page.pinnedThreadsCalls.length - calls} times`);
  assert.match(page.pinnedThreadsCalls.at(-1), /include_system=true/);

  calls = page.pinnedThreadsCalls.length;
  await synced(null, 1800000001000);
  assert.deepStrictEqual(pickerRowIds(page), [real.id],
    "hiding left the weekly thread in the open filter, or stranded it empty");
  assert.equal(page.pinnedThreadsCalls.length, calls + 1);
  assert.doesNotMatch(page.pinnedThreadsCalls.at(-1), /include_system/);

  // Closed, it still waits to be asked: this fix is the open surface, not an eager refetch.
  await page.el("thread-select").dispatch("pointerdown");
  await page.settle();
  assert.equal(pickerPopup(page).hidden, true, "fixture: the popup didn't close");
  calls = page.pinnedThreadsCalls.length;
  await synced("1", 1800000002000);
  assert.equal(page.pinnedThreadsCalls.length, calls, "a closed filter read itself again");
  await openPicker(page);
  await page.settle();
  assert.equal(page.pinnedThreadsCalls.length, calls + 1, "reopening didn't read the filter");
  assert.deepStrictEqual(pickerRowIds(page), [WEEKLY, real.id]);
});

/** A plain channel: the weekly root, threadless as an unanswered one is, among real messages. */
const plainChannel = (system = true) => [
  message({ id: "9201", content: "the first real message" }),
  system
    ? message({ id: "9202", content: "vibe-talk glossary definitions, week of 2026-12-21",
      system: STAMP, ...OWN })
    : message({ id: "9202", content: "the runner is wedged again" }),
  message({ id: "9203", content: "a real message after it" }),
  message({ id: "9204", content: "the last real message" }),
];

async function plainPage(store = new Map([[KEY, "1"]])) {
  const page = newPage(store);
  page.systemMessagesSupported = true;
  await signIn(page);
  return page;
}

test("`#3469 system-messages-page`: autoplay steps over a shown system row both ways, and a tap still reads it without archiving it", async () => {
  // The #3401 bridge-warning walk, inverted where it should be: a warning is read
  // automatically and folds, while this is neither. The sweep is what they share.
  const sweep = async (mode, start) => {
    const page = await plainPage(new Map([[KEY, "1"], ["vibe-talk.voice.autoplay", mode]]));
    // A plain channel reads its page, and that read carries the flag too.
    const rows = await inReadingMode(page, plainChannel());
    assert.ok(page.requests.some((path) => /\/page\?.*include_system=true/.test(path)),
      "the plain channel's page read didn't ask for system traffic");
    assert.deepStrictEqual(page.prepareCalls.flatMap((call) => call.ids || []),
      ["9201", "9203", "9204"], "background preparation spent itself on infrastructure");
    await rows[start].dispatch("click", {});
    await page.settle();
    for (let at = 0; at < 2; at += 1) {
      await page.players.at(-1).end();
      await page.settle();
    }
    return { heard: readAloudMessages(page), dismissed: page.dismissCalls };
  };
  assert.deepStrictEqual((await sweep("1", 0)).heard, ["9201", "9203", "9204"],
    "the forward sweep read the envelope, or skipped a real message round it");
  assert.deepStrictEqual((await sweep("reverse", 3)).heard, ["9204", "9203", "9201"],
    "the reverse sweep read the envelope, or skipped a real message round it");

  // By hand is another matter: the reader asked for that message, so the tap prepares its
  // own row and reads it. Its ending archives nothing, though — an envelope heard whole
  // hasn't been dealt with, and greying it would be a Done the server never took.
  const page = await plainPage(new Map([[KEY, "1"], ["vibe-talk.voice.autoplay", "0"]]));
  const rows = await inReadingMode(page, plainChannel());
  await rows[1].dispatch("click", {});
  await page.settle();
  assert.deepStrictEqual(page.prepareCalls.at(-1).ids, ["9202"],
    "the tap didn't prepare the message it asked for");
  assert.deepStrictEqual(readAloudMessages(page), ["9202"], "a tapped system row wasn't read");
  await page.players.at(-1).end();
  await page.settle();
  await page.settle();
  assert.deepStrictEqual(page.dismissCalls, [], "hearing it whole archived infrastructure");
  assert.equal(rowWithId(page, "9202").getAttribute("data-archived"), "false");
});

test("`#3469 system-messages-page`: Fold read leaves system rows standing between read runs", async () => {
  const record = { id: WEEKLY, root_message_id: "9102", is_root: true, reply_count: 2,
    reply_count_exact: true, system: STAMP };
  const messages = [
    message({ id: "9098", content: "dealt with one" }),
    message({ id: "9099", content: "dealt with two" }),
    message({ id: "9102", content: "vibe-talk glossary definitions, week of 2026-12-21",
      system: STAMP, thread: record, ...OWN }),
    message({ id: "9103", content: "kvm means the kernel virtual machine here",
      system: STAMP, thread: { ...record, is_root: false } }),
    message({ id: "9104", content: "perf means the profiler here",
      system: STAMP, thread: { ...record, is_root: false } }),
    message({ id: "9108", content: "dealt with three" }),
    message({ id: "9109", content: "dealt with four" }),
    message({ id: "9110", content: "still to do" }),
  ];
  const data = { messages, threads: [{ id: WEEKLY, root: messages[2],
    title: "vibe-talk glossary definitions", reply_count: 2, reply_count_exact: true,
    updated_at: messages[4].timestamp, system: STAMP }] };
  const { page } = await shownPage(data, (p) => {
    for (const id of ["9098", "9099", "9108", "9109"]) p.dealtWith.add(id);
  });
  await readModeTo(page, "Fold read");
  // Two runs, and the thread isn't in either: "nothing here is still to do" used to be
  // what read meant, and under that reading the whole stretch would be one line.
  const lines = page.el("discord-log").children
    .filter((row) => row.getAttribute("data-read-run") === "head" && !row.hidden)
    .map((row) => String(row.readRunLine ? row.readRunLine.textContent : ""));
  assert.equal(lines.length, 2, `Fold read drew ${lines.length} runs: ${lines}`);
  assert.ok(lines.every((line) => /2\s+folded/.test(line)), `a run counted the thread: ${lines}`);
  for (const id of ["9102", "9103", "9104"]) {
    assert.equal(rowWithId(page, id).hasAttribute("data-read-run"), false,
      `Fold read folded ${id} in with the read messages round it`);
    assert.equal(rowWithId(page, id).hidden, false, `Fold read hid ${id}`);
  }
});

test("`#3469 system-messages-page`: Fold read leaves a system card standing between read threads, marked and counted as neither", async () => {
  const page = newPage(new Map([[KEY, "1"]]));
  const data = manyThreads(7);
  for (const m of data.messages) {
    if (m.thread.id.endsWith("/t3")) {
      m.system = STAMP;
      m.thread = { ...m.thread, system: STAMP };
    }
  }
  data.threads[3].system = STAMP;
  data.threads[3].root = data.messages.find((m) => m.id === "306");
  page.threadingSupported = true;
  page.systemMessagesSupported = true;
  page.threads = data.threads;
  page.messages = data.messages;
  for (const m of data.messages) {
    if (!m.thread.id.endsWith("/t3") && !m.thread.id.endsWith("/t6")) page.dealtWith.add(m.id);
  }
  forwardTimeline(page);
  await signIn(page);
  await showDiscord(page, data.messages);
  await twoColumns(page);
  await page.settle();
  const card = cardRow(page, "spaces/A/threads/t3");
  assert.equal(card.getAttribute("data-system"), "true");
  assert.deepStrictEqual(systemChipOf(card), [false, "System"],
    "a fresh card carried data-system with no word beside it");
  assert.equal(card.hasAttribute("data-thread-read"), false, "the card was drawn read");
  assert.equal(card.hasAttribute("data-unread"), false, "the card was drawn unread");
  assert.doesNotMatch(card.text(), /unread|new/, "the card counted infrastructure");
  // The control: the newest thread really does owe the reader something.
  assert.match(cardRow(page, "spaces/A/threads/t6").text(), /1 unread/);

  await readModeTo(page, "Fold read");
  const lines = page.el("side-cards").children
    .filter((row) => row.getAttribute("data-read-run") === "head" && !row.hidden)
    .map((row) => String(row.readRunLine ? row.readRunLine.textContent : ""));
  assert.deepStrictEqual(lines, ["… 3 folded messages …", "… 2 folded messages …"],
    "the system card joined a run of read threads, or broke one it shouldn't");
  assert.equal(cardRow(page, "spaces/A/threads/t3").hidden, false);
  assert.equal(cardRow(page, "spaces/A/threads/t3").hasAttribute("data-read-run"), false);
});

test("`#3469 system-messages-page`: the unread keys and the Unread chip step over system traffic", async () => {
  const { page } = await shownPage();
  page.el("scroll-area").scrollTop = 0;
  await press(page, page.el("scroll-area"), "ArrowDown");
  assert.equal(selectedId(page), "9101");
  await pressHere(page, "n");
  assert.equal(selectedId(page), "9105", "n landed on infrastructure");
  await pressHere(page, "ArrowUp", { shiftKey: true });
  assert.equal(selectedId(page), "9101", "Shift+Up landed on infrastructure");
  await pressHere(page, "ArrowDown", { shiftKey: true });
  assert.equal(selectedId(page), "9105", "Shift+Down landed on infrastructure");
  // Ordinary movement is untouched, which is what keeps the row selectable and answerable.
  await pressHere(page, "k");
  assert.equal(selectedId(page), "9104", "a system row can't be reached at all");

  // The chip: everything on screen read, one real message unread above, and a system row
  // newer than it. The chip owes the reader the real one.
  const tall = async (unreadReal) => {
    const p = await plainPage();
    const messages = tallChannel(30);
    messages[4] = { ...messages[4], id: "9202", system: STAMP,
      content: longMessage("vibe-talk glossary definitions") };
    for (const m of messages) {
      if (m.id !== "9202" && !(unreadReal && m.id === "3")) p.dealtWith.add(m.id);
    }
    await showDiscord(p, messages);
    assert.ok(atBottomOf(p.el("scroll-area")), "fixture: the channel didn't open at its foot");
    return p;
  };
  const chip = await tall(true);
  assert.equal(chip.el("jump-unread").hidden, false, "a read screen with work above offered no way up");
  await chip.el("jump-unread").click();
  await chip.settle();
  assert.ok(atTheHead(chip, rowWithId(chip, "3")),
    "the chip jumped to the system row instead of the newest unread above");
  // With nothing above but infrastructure, there's no chip to offer.
  const only = await tall(false);
  assert.equal(only.el("jump-unread").hidden, true,
    "the chip stood over infrastructure alone");
});

test("`#3469 system-messages-page`: Unread only leaves loaded infrastructure out of the rows, the thread list and the unpacked block", async () => {
  // `#3506` asked whether a loaded row was read and took no for unread.
  // That was true until infrastructure carried a third state: a system row
  // isn't read, so it stood and counted in the channel and the thread list,
  // and an unpacked one counted as a hit under its hidden card, while the
  // server's far hits in the same search already left it out. The ordinary
  // thread beside it is the control in every shape — its root is dealt with
  // and its answer isn't — and a plain system row stands beside the weekly
  // thread, since a thread isn't what makes the traffic infrastructure.
  const data = weeklyData();
  for (const m of data.messages) m.content += " kestrel";
  const real = { id: "spaces/A/threads/real", root_message_id: "9106", is_root: true,
    reply_count: 1, reply_count_exact: true };
  data.messages.push(
    message({ id: "9106", content: "a real kestrel question", thread: real }),
    message({ id: "9107", content: "a real kestrel answer", thread: { ...real, is_root: false } }),
    message({ id: "9108", content: "a plain system kestrel note", system: STAMP }));
  data.threads.push({ id: real.id, root: data.messages.at(-3), title: "A real question",
    reply_count: 1, reply_count_exact: true, updated_at: data.messages.at(-2).timestamp });
  const make = async () => {
    const { page } = await shownPage(data, (p) => {
      p.messages = data.messages;
      forwardTimeline(p);
      p.dealtWith.add("9101");
      p.dealtWith.add("9106");
    });
    await page.settle();
    if (page.el("search-field").hidden) await page.el("search-toggle").click();
    await page.el("search-unread-only").click();
    await page.settle();
    return page;
  };
  const matched = (page, list = "discord-log") => page.el(list).children
    .filter((li) => !li.hidden && !li.hasClass("search-hidden") && li.getAttribute("data-id"))
    .map((li) => li.getAttribute("data-id"));

  // Loaded rows, with nothing typed and then with a word every row matches:
  // only the ordinary work stands, and the count says the same thing.
  const page = await make();
  assert.deepStrictEqual(matched(page), ["9105", "9107"],
    "loaded infrastructure stood under Unread only");
  assert.equal(page.el("search-count").textContent, "2 of 8 loaded",
    "the count included infrastructure the rows don't want");
  await search(page, "kestrel");
  await page.settle();
  assert.deepStrictEqual(matched(page), ["9105", "9107"],
    "a typed search brought the system rows back");
  assert.equal(page.el("search-count").textContent, "2 of 8 loaded");

  // The thread list's own card, which the search rows choose rather than the
  // cards' filter: the weekly card goes and the waiting thread stays.
  await page.el("channel-view-threads").click();
  await page.settle();
  const listed = page.el("thread-list").children;
  const weeklyCard = listed.find((card) => card.getAttribute("data-context-id") === WEEKLY);
  const realCard = listed.find((card) => card.getAttribute("data-context-id") === real.id);
  assert.ok(weeklyCard && realCard, "fixture: the thread list doesn't hold both threads");
  assert.equal(weeklyCard.getAttribute("data-system"), "true");
  assert.equal(weeklyCard.hasClass("search-hidden"), true,
    "a system card stood in the thread list under Unread only");
  assert.equal(realCard.hasClass("search-hidden"), false,
    "the waiting thread's card went with the system one");
  assert.equal(page.el("search-count").textContent, "1 of 2 loaded");

  // Unpacked among the cards. The weekly card is hidden by its own answer,
  // so its block is hidden with it either way; `search-hidden` is what the
  // unpacked rows answer for themselves, and it's where a system reply used
  // to count as a fresh hit. The real answer still stands in the open.
  const cards = await make();
  await pickThread(cards, "threads");
  await cards.settle();
  await cards.el("side-unpack").click();
  await cards.settle();
  const unpacked = cards.el("side-cards").children
    .filter((li) => li.getAttribute("data-unpack-thread"));
  const systemRows = unpacked.filter((li) => li.getAttribute("data-system") === "true");
  assert.deepStrictEqual(systemRows.map((li) => li.getAttribute("data-id")), ["9103", "9104"],
    "fixture: the weekly thread didn't unpack its replies");
  assert.ok(systemRows.every((li) => li.hasClass("search-hidden")),
    "an unpacked system row counted as a fresh hit under Unread only");
  const answer = unpacked.find((li) => li.getAttribute("data-id") === "9107");
  assert.ok(answer && !answer.hidden && !answer.hasClass("search-hidden"),
    "the unpacked ordinary answer went with the system rows");
  assert.equal(cardRow(cards, WEEKLY).hasClass("search-hidden"), true);
  assert.equal(cards.el("search-count").textContent, "1 of 2 threads");
});

test("`#3469 system-messages-page`: counts leave out what's held and what isn't, on Main, in the picker and at the top of the thread", async () => {
  // The server leaves a system thread's counts absent rather than zero, and absent means
  // "unknown, so infer it" everywhere else. This root reports five replies with one held,
  // which is the shape that would print "1+ unread" if the inference ran — as it does on
  // the ordinary thread beside it, which is the control.
  const data = weeklyData();
  data.messages = data.messages.filter((m) => m.id !== "9104");
  for (const m of data.messages) if (m.thread) m.thread = { ...m.thread, reply_count: 5 };
  data.threads[0].reply_count = 5;
  const real = { id: "spaces/A/threads/real", root_message_id: "9106", is_root: true,
    reply_count: 5, reply_count_exact: true };
  data.messages.push(
    message({ id: "9106", content: "a real question", thread: real }),
    message({ id: "9107", content: "one held answer", thread: { ...real, is_root: false } }));
  data.threads.push({ id: real.id, root: data.messages.at(-2), title: "A real question",
    reply_count: 5, reply_count_exact: true, updated_at: data.messages.at(-1).timestamp });
  const { page } = await shownPage(data);
  await pickThread(page, "main");
  await page.settle();
  assert.equal(unreadChip(page, "9102"), null, "Main counted the weekly thread");
  assert.equal(rowWithId(page, "9102").getAttribute("data-unread-replies"), null,
    "the root claims unread replies, which the keys and the chip would both believe");
  assert.match(rowWithId(page, "9102").text(), /5 replies/,
    "the replies themselves went uncounted; only the read state is nobody's");
  assert.equal(unreadChip(page, "9106").textContent, "1+ unread",
    "fixture: the ordinary thread doesn't show the inference this test is about");

  // The Threads list's own card, which another painter builds.
  await page.el("channel-view-threads").click();
  await page.settle();
  const listed = page.el("thread-list").children
    .find((card) => card.getAttribute("data-context-id") === WEEKLY);
  assert.ok(listed, "the Threads list doesn't hold the weekly thread");
  assert.equal(listed.getAttribute("data-system"), "true");
  assert.deepStrictEqual(systemChipOf(listed), [false, "System"],
    "the Threads list card isn't marked where it stands");
  assert.doesNotMatch(listed.text(), /unread/, "the Threads list counted infrastructure");
  await pickThread(page, "main");
  await page.settle();

  await openPicker(page);
  const rows = pickerRows(page);
  const weekly = rows.find((row) => row.value === `thread:${WEEKLY}`);
  assert.ok(weekly, "the picker doesn't offer the weekly thread");
  assert.equal(weekly.row.getAttribute("data-system"), "true");
  assert.deepStrictEqual(systemChipOf(weekly.row), [false, "System"],
    "the picker row isn't marked where it stands");
  assert.doesNotMatch(weekly.row.text(), /unread/, "the picker badged infrastructure");
  assert.match(rows.find((row) => row.value === "thread:spaces/A/threads/real").row.text(),
    /1\+ unread/);
  // The native select's label carries the word too, since that's what a screen reader gets.
  assert.ok(page.el("thread-select").children
    .some((option) => /System/.test(option.textContent)),
    "the select's own label doesn't say which thread is the server's");

  await threadBadge(rowWithId(page, "9102")).click();
  await page.settle();
  assert.equal(headerCard(page, "thread-card").unread, "",
    "the card at the top of the thread counted it");
  assert.deepStrictEqual(systemChipOf(page.el("thread-card")), [false, "System"],
    "the header card isn't marked");
});

test("`#3469 system-messages-page`: an unanswered weekly root and a blank envelope stand as system rows", async () => {
  // The stamp on the message is what makes this work: a weekly root nobody has answered
  // has no thread record yet, and it would be invisible to anything reading only that.
  // The blank one matters for the opposite reason — Hide empty is on by default, and an
  // envelope with nothing in it mustn't vanish as though it were an empty message.
  const page = await plainPage();
  await showDiscord(page, [
    message({ id: "9201", content: "a real message" }),
    message({ id: "9202", content: "vibe-talk glossary definitions, week of 2026-12-21",
      system: STAMP, ...OWN }),
    message({ id: "9203", content: "", system: STAMP, ...OWN }),
    message({ id: "9204", content: "another real message" }),
  ]);
  assert.deepStrictEqual(shownIds(page), ["9201", "9202", "9203", "9204"]);
  for (const id of ["9202", "9203"]) {
    assert.equal(rowWithId(page, id).getAttribute("data-system"), "true");
    assert.deepStrictEqual(systemChipOf(rowWithId(page, id)), [false, "System"]);
    assert.equal(doneButton(rowWithId(page, id)).hidden, true);
  }
  // A message that merely says the same words, unstamped, is ordinary work. The page
  // never judges titles, or a phone and a desk could disagree about a thread.
  const lookalike = await plainPage();
  await showDiscord(lookalike, [
    message({ id: "9202", content: "vibe-talk glossary definitions, week of 2026-12-21" })]);
  assert.equal(rowWithId(lookalike, "9202").getAttribute("data-system"), "false",
    "the page classed a message by its title");
});

test("`#3469 system-messages-page`: an older server disables the switch, says why, and keeps the choice for a server that can act on it", async () => {
  const page = newPage(new Map([[KEY, "1"]]));
  page.threadingSupported = true;
  const data = weeklyData();
  page.threads = data.threads;
  await signIn(page);
  await showDiscord(page, data.messages);
  // The older server doesn't class its own threads, so they're in the feed unmarked. A
  // live checkbox here wouldn't just do nothing; it would promise the feed was clear.
  assert.deepStrictEqual(shownIds(page), ["9101", "9102", "9103", "9104", "9105"]);
  assert.equal(rowWithId(page, "9102").getAttribute("data-system"), "false");
  const toggle = page.el("show-system-messages");
  const why = page.el("system-messages-unavailable");
  assert.equal(toggle.disabled, true, "the switch is live on a server that can't act on it");
  assert.equal(toggle.checked, false, "the switch shows a choice that isn't in force");
  assert.equal(why.hidden, false, "nothing says why the switch can't be used");
  assert.match(why.textContent, /doesn't understand system messages yet/);
  assert.match(HTML_CODE,
    /<input id="show-system-messages" type="checkbox" aria-describedby="system-messages-unavailable" disabled \/>/,
    "the switch doesn't ship disabled with its reason described by it");
  assert.deepStrictEqual(flagged(page.requests), [],
    "a kept choice flagged reads to a server that doesn't know the flag");
  assert.equal(page.storage.get(KEY), "1", "the older server threw the reader's choice away");

  // A change arriving some other way — a script, an accessibility tool — puts the switch
  // back as it stands and claims nothing.
  await toggle.setChecked(true);
  await page.settle();
  assert.equal(toggle.checked, false);
  assert.doesNotMatch(page.el("status").textContent, /system messages are/);
  assert.deepStrictEqual(flagged(page.requests), []);

  // And the choice comes back where the server can act on it.
  const fresh = weeklyData();
  const again = reloadWith(page.storage, fresh.messages, (p) => {
    p.threadingSupported = true;
    p.systemMessagesSupported = true;
    p.threads = fresh.threads;
  });
  await reopenedChannel(again);
  await again.settle();
  assert.equal(again.el("show-system-messages").checked, true,
    "the kept choice didn't survive the older server");
  assert.equal(again.el("show-system-messages").disabled, false);
  assert.deepStrictEqual(shownIds(again), ["9101", "9102", "9103", "9104", "9105"]);
  assert.ok(again.timelineCalls.every((path) => path.includes("include_system=true")),
    "the reopen read unflagged, so the saved rows would have stood in for the thread");
});

test("`#3469 system-messages-page`: another device moving the switch reads this page again, and says nothing", async () => {
  const { page } = await systemPage(weeklyData(), new Map(), (p) => {
    p.clientSettingsSupported = true;
  });
  await page.settle();
  assert.deepStrictEqual(shownIds(page), ["9101", "9105"]);
  assert.ok(page.clientSettingsCalls.some((call) => call.method === "GET"),
    "fixture: the settings sync never started");
  const said = page.el("status").textContent;
  const reads = page.timelineCalls.length;
  // A frame on the channel stream, as the server broadcasts one device's write to the rest.
  await deliver(page, page.stream(),
    sseSettings([{ key: KEY, value: "1", updated_ms: 1800000000000 }]));
  await page.settle();
  await page.settle();
  assert.deepStrictEqual(shownIds(page), ["9101", "9102", "9103", "9104", "9105"],
    "a synced arrival didn't bring the thread");
  assert.ok(page.timelineCalls.slice(reads)
    .some((path) => /reason=reset&include_system=true/.test(path)),
    "the arrival redrew what was held instead of reading again");
  assert.equal(page.el("show-system-messages").checked, true, "the switch didn't follow");
  assert.equal(page.el("status").textContent, said,
    "the reader here didn't ask, so the list changing is report enough");

  // A forget is the default arriving, and the default is hidden.
  await deliver(page, page.stream(),
    sseSettings([{ key: KEY, value: null, updated_ms: 1800000001000 }]));
  await page.settle();
  await page.settle();
  assert.deepStrictEqual(shownIds(page), ["9101", "9105"], "a forgotten choice left the thread up");
  assert.equal(page.el("show-system-messages").checked, false);
  // The same value again is no move at all, so it costs no read.
  const settled = page.timelineCalls.length;
  await deliver(page, page.stream(),
    sseSettings([{ key: KEY, value: null, updated_ms: 1800000002000 }]));
  await page.settle();
  assert.equal(page.timelineCalls.length, settled, "an arrival that changed nothing read again");
});

test("`#3469 system-messages-page`: nothing by accident gives infrastructure a Done, and Through here still works round it", async () => {
  const { page } = await shownPage();
  page.el("scroll-area").scrollTop = 0;
  await press(page, page.el("scroll-area"), "ArrowDown");
  await pressHere(page, "j");
  assert.equal(selectedId(page), "9102", "fixture: the envelope isn't selected");
  // e chooses its next row before it acts, so a no-op further down would still advance the
  // reader past a row they were looking at.
  await pressHere(page, "e");
  assert.equal(selectedId(page), "9102", "e moved the selection off infrastructure");
  assert.deepStrictEqual(page.dismissCalls, [], "e dismissed infrastructure");
  await pressHere(page, "E", { shiftKey: true });
  assert.deepStrictEqual(page.dismissCalls, [], "Shift+E dismissed infrastructure");
  assert.match(page.el("status").textContent, /carry no read state, so nothing was marked/,
    "Shift+E didn't say why it marked nothing");
  assert.equal(rowWithId(page, "9102").getAttribute("data-archived"), "false");

  // Shift+O is the reader's own hand, so it folds the envelope away where Fold read
  // wouldn't — without marking it, and its line counts it as neither read nor unread.
  await pressHere(page, "O", { shiftKey: true });
  await page.settle();
  await page.settle();
  assert.equal(rowWithId(page, "9102").getAttribute("data-read-run"), "head",
    "Shift+O refused the reader's own fold");
  assert.doesNotMatch(String(rowWithId(page, "9102").readRunLine.textContent), /unread/,
    "the folded line counted infrastructure as unread");
  assert.deepStrictEqual(page.dismissCalls, [], "Shift+O marked infrastructure Done");

  // Through here on a system boundary: the ordinary message above it is Done, the traffic
  // itself isn't named, and the count said is the count stored.
  await throughHere(page, "9103");
  assert.deepStrictEqual(page.dismissCalls, [{ messages: ["9101"] }],
    "Through here named the system thread, or marked nothing at all");
  assert.equal(rowWithId(page, "9101").getAttribute("data-archived"), "true");
  for (const id of ["9102", "9103"]) {
    assert.equal(rowWithId(page, id).getAttribute("data-archived"), "false");
  }
  assert.equal(page.el("status").textContent, "Marked 1 message read.");
});

test("`#3469 system-messages-page`: replying in the thread surfaces it, and the Done for what the reply answered isn't lost", async () => {
  // The one bypass of the system filter. The server surfaces a thread a landed post joined
  // before it answers the post, and the page marks what the reply answered in that same
  // turn, so the stamp it still holds is stale by construction. A filter keyed on held
  // copies would drop exactly this Done.
  const { page } = await shownPage();
  await pickThread(page, "main");
  await threadBadge(rowWithId(page, "9102")).click();
  await page.settle();
  await replyAndSend(page, "9103", "thanks, that definition helps");
  await page.settle();
  await page.settle();
  assert.equal(page.repliesPosted.at(-1).body.thread_id, WEEKLY,
    "fixture: the reply didn't join the thread");
  assert.deepStrictEqual(page.dismissCalls, [{ messages: ["9103"] }],
    "the stale stamp ate the Done for what the reply answered");
  assert.ok(page.dealtWith.has("9103"), "the server didn't store it");
  // Nothing classes the row locally: the chip waits for the next read, while the real Done
  // greys as any other.
  assert.equal(rowWithId(page, "9103").getAttribute("data-archived"), "true");
  await pollOnce(page);
  assert.equal(rowWithId(page, "9103").getAttribute("data-system"), "false",
    "the surfaced thread still says System after a read");
  assert.equal(rowWithId(page, "9103").getAttribute("data-archived"), "true");
  assert.equal(doneButton(rowWithId(page, "9103")).hidden, false,
    "ordinary work didn't get its Done button back");
});

test("`#3469 system-messages-page`: a shown system message arriving during a call is drawn but never relayed, and the all-channel stream stays unflagged", async () => {
  const page = newPage(new Map([[KEY, "1"]]));
  page.systemMessagesSupported = true;
  await startTalking(page);
  page.messages = [];
  await cycleView(page);
  await page.settle();
  // The channel stream carries the flag, since it draws rows. The stream of every channel
  // draws nothing and only relays news into a call, so flagging it would feed a call
  // infrastructure the reader never asked to hear there.
  assert.match(page.streamOpens.at(-1).path, /include_system=true/);
  assert.ok(page.watchOpens.length > 0, "fixture: the call didn't follow every channel");
  assert.ok(page.watchOpens.every((open) => open.path === "/api/v1/live/stream"),
    `the all-channel stream was flagged: ${page.watchOpens.map((open) => open.path)}`);

  const stream = page.stream();
  await setReadNew(page, "full");
  await deliver(page, stream, sseMessage(message({ id: "9301",
    content: "kvm means the kernel virtual machine", system: STAMP })));
  await speakRelay(page);
  assert.deepStrictEqual(relayed(page), [], "infrastructure was read into the call");
  assert.deepStrictEqual(shownIds(page), ["9301"],
    "the row belongs in the channel; it's the relay that's suppressed");
  assert.equal(rowWithId(page, "9301").getAttribute("data-system"), "true");
  // The control: the real message after it is relayed, and the envelope doesn't ride along.
  await deliver(page, stream, sseMessage(message({ id: "9302",
    content: "The deploy finished cleanly." })));
  await speakRelay(page);
  const sent = relayed(page);
  assert.equal(sent.length, 1, "the real message after it wasn't relayed");
  assert.match(sent[0].text, /deploy finished cleanly/);
  assert.doesNotMatch(sent[0].text, /kernel virtual machine/);
});

test("`#3469 system-messages-page`: a pinned envelope stands only where the read asked for it", async () => {
  const { page } = await shownPage();
  await tapPin(page, rowWithId(page, "9102"));
  await showPinned(page);
  await page.settle();
  assert.deepStrictEqual(pinnedIds(page), ["9102"]);
  // The server classes the pin as it serves it — the page never sent a stamp — so a pin
  // older than anything loaded still renders honestly, with no Done button.
  const pinned = page.el("pinned-log").children[0];
  assert.equal(pinned.getAttribute("data-system"), "true");
  assert.deepStrictEqual(systemChipOf(pinned), [false, "System"]);
  assert.equal(doneButton(pinned).hidden, true);

  await moveToggle(page, false);
  assert.deepStrictEqual(pinnedIds(page), [], "hiding left the pinned envelope standing");
  await moveToggle(page, true);
  assert.deepStrictEqual(pinnedIds(page), ["9102"],
    "the Pinned filter the reader chose didn't survive, or the pin wasn't read again");
});

test("`#3469 system-messages-page`: an open search is asked again under the flag, and a quoted hit says what it is", async () => {
  // Search hits, placed rows and seams are all claims drawn under one flag, so the toggle
  // ends the walks and asks an open search again rather than leaving its answer standing.
  // The hit here lives in another channel, which is the surface that quotes a message
  // instead of drawing a real card for it.
  const { page } = await systemPage(weeklyData(), new Map(), (p) => {
    p.messageCache = messageCacheStatus();
  });
  const elsewhere = { ...message({ id: "990", content: "a kestrel definition from the server",
    system: STAMP, timestamp: "2026-08-03T09:00:00Z" }), channel_id: "2220000000000000002" };
  const scope = (fields = {}) => ({ channel: CHANNEL, state: "searched", examined: 120,
    searched_back_to_ms: Date.parse("2026-08-01T12:00:00Z"),
    held_from_ms: Date.parse("2026-08-01T12:00:00Z"), top_level_only: true, whole: false,
    expanding: true, capped: 0, partial: 0, withheld: 0, stale: 0, ...fields });
  // The server's rule, stated where the test stands it up: no flag, no infrastructure.
  page.serverSearch = async (path) => json(200, {
    hits: path.includes("include_system=true") ? [elsewhere] : [],
    scopes: [scope(), scope({ channel: { ...CHANNEL, id: "2220000000000000002", label: "ops" },
      whole: true, expanding: false })],
    upstream: "none", untrusted_content_notice: "third-party text" });
  const delay = sourceConstant("SERVER_SEARCH_DELAY_MS");
  await search(page, "kestrel");
  await page.settle();
  page.expireTimers(delay);
  await page.settle();
  await page.el("search-all-channels").setChecked(true);
  await page.settle();
  page.expireTimers(delay);
  await page.settle();
  assert.ok(page.serverSearchCalls.length > 0, "fixture: the server was never asked");
  assert.ok(page.serverSearchCalls.every((path) => !path.includes("include_system")),
    "a search asked for infrastructure while the switch was off");
  assert.deepStrictEqual(
    page.el("discord-log").children.filter((li) => li.getAttribute("data-server-hit")), []);

  const asked = page.serverSearchCalls.length;
  await moveToggle(page, true);
  page.expireTimers(delay);
  await page.settle();
  await page.settle();
  assert.ok(page.serverSearchCalls.length > asked, "the open search wasn't asked again");
  assert.ok(page.serverSearchCalls.slice(asked)
    .every((path) => path.includes("include_system=true")),
    `the re-asked search went unflagged: ${page.serverSearchCalls.slice(asked)}`);
  const quoted = page.el("discord-log").children
    .filter((li) => li.getAttribute("data-server-hit"));
  assert.deepStrictEqual(quoted.map((li) => li.getAttribute("data-id")), ["990"],
    "the system hit didn't stand in the search");
  assert.equal(quoted[0].getAttribute("data-system"), "true");
  assert.deepStrictEqual(systemChipOf(quoted[0]), [false, "System"],
    "a quoted hit doesn't say what it is");
});

// --- `#3469` review: acts that answer in another state --------------------------------------
//
// A cold review found the epoch and the third state holding, and thirteen places where an act
// started in one state answered in another — a side choice kept for a channel nobody's looking
// at, arrival news, a dismissal stored nothing for, a pin answer after the hidden list, a stream
// started in a pocket, a capability with no read owed, a summary in the UI record, a link to a
// hidden thread, a transcript reference unmarked, thread presence. Each test below stages the
// act so the old code would show it; only moving the switch and looking would pass on every one.

test("`#3469 system-messages-page`: hiding in one channel drops another channel's weekly thread from the right, and keeps an ordinary one", async () => {
  // The side choice is kept per channel, and the toggle used to judge only the channel on
  // screen. Returning to the other one re-selected whatever the map held for it, so it read
  // the weekly thread unflagged — a thread that read can't support, since the server never
  // sent it. Both channels here hold both threads, as the fixture's server does; what's
  // per-channel is the choice, which is the thing under test.
  const data = weeklyData();
  const real = { id: "spaces/A/threads/real", root_message_id: "9106", is_root: true,
    reply_count: 1, reply_count_exact: true };
  data.messages.push(
    message({ id: "9106", content: "a real question", thread: real }),
    message({ id: "9107", content: "a real answer", thread: { ...real, is_root: false } }));
  data.threads.push({ id: real.id, root: data.messages.at(-2), title: "A real question",
    reply_count: 1, reply_count_exact: true, updated_at: data.messages.at(-1).timestamp });
  const { page } = await shownPage(data, (p) => {
    p.channels = [{ ...CHANNEL }, { ...OTHER_CHANNEL }];
  });
  await twoColumns(page);
  await threadBadge(rowWithId(page, "9102")).click();
  await page.settle();
  assert.deepStrictEqual(sideIds(page), ["9102", "9103", "9104"],
    "fixture: the weekly thread isn't on the right in the first channel");

  await changeChannelTo(page, OTHER_CHANNEL.id);
  await page.settle();
  assert.ok(inTwoColumns(page), "changing channel left two columns");
  assert.deepStrictEqual(sideIds(page), [], "the first channel's thread is still drawn on the right");
  await threadBadge(rowWithId(page, "9106")).click();
  await page.settle();
  assert.deepStrictEqual(sideIds(page), ["9106", "9107"],
    "fixture: the ordinary thread isn't on the right in the second channel");

  await moveToggle(page, false);
  assert.deepStrictEqual(sideIds(page), ["9106", "9107"],
    "hiding took the ordinary thread on screen off the right");

  // Back to the first channel: its cards, with no weekly card among them, and no read of
  // the weekly thread to get there.
  const reads = page.timelineCalls.length;
  await changeChannelTo(page, CHANNEL.id);
  await page.settle();
  await page.settle();
  assert.ok(inTwoColumns(page), "coming back left two columns");
  assert.equal(page.el("side-list").hidden, false,
    "the first channel didn't open on its cards");
  assert.deepStrictEqual(sideIds(page), [],
    "the weekly thread is still selected on the right after the reader hid it elsewhere");
  assert.deepStrictEqual(cardIds(page), [real.id],
    "the cards don't hold exactly the ordinary thread");
  assert.ok(page.timelineCalls.length > reads, "fixture: coming back read nothing at all");
  assert.deepStrictEqual(
    page.timelineCalls.slice(reads).filter((path) => decodeURIComponent(path).includes(WEEKLY)),
    [], "coming back read the hidden weekly thread");
  assert.ok(!shownIds(page).some((id) => ["9102", "9103", "9104"].includes(id)),
    "a weekly row is standing in the first channel");

  // The control: the second channel's ordinary choice is still its choice. A fix that
  // simply threw every side choice away would pass everything above.
  await changeChannelTo(page, OTHER_CHANNEL.id);
  await page.settle();
  assert.deepStrictEqual(sideIds(page), ["9106", "9107"],
    "hiding infrastructure threw the ordinary side thread away too");
});

/**
 * A threaded channel tall enough to read up: fourteen long ordinary messages and the
 * weekly thread, built in the order they stand, since `message()` stamps each one a minute
 * after the last. At the foot, the weekly reply is genuinely the newest row in All;
 * first, its thread is old history a new definition can arrive in. `weeklyData` can't
 * serve either case — it's short, and it puts an ordinary message after the thread.
 */
function tallData(weeklyAtFoot = false) {
  const rootId = weeklyAtFoot ? "9301" : "9102";
  const record = { id: WEEKLY, root_message_id: rootId, is_root: true, reply_count: 2,
    reply_count_exact: true, system: STAMP };
  const weekly = () => [
    message({ id: rootId, content: longMessage("vibe-talk glossary definitions"),
      system: STAMP, thread: record, ...OWN }),
    message({ id: weeklyAtFoot ? "9302" : "9103",
      content: longMessage("kvm means the kernel virtual machine here"),
      system: STAMP, thread: { ...record, is_root: false } }),
    message({ id: weeklyAtFoot ? "9303" : "9104",
      content: longMessage("perf means the profiler here"),
      system: STAMP, thread: { ...record, is_root: false } }),
  ];
  const ordinary = () => Array.from({ length: 14 }, (_unused, i) =>
    message({ id: String(9201 + i), content: longMessage(`ordinary message ${i + 1}`) }));
  const messages = weeklyAtFoot ? [...ordinary(), ...weekly()] : [...weekly(), ...ordinary()];
  const held = messages.filter((m) => m.system);
  return { messages, record, threads: [{ id: WEEKLY, root: held[0],
    title: "vibe-talk glossary definitions", reply_count: 2, reply_count_exact: true,
    updated_at: held.at(-1).timestamp, system: STAMP }] };
}

/** Put the reader halfway up the list, with the jump up and saying nothing arrived. */
async function inScrollback(page) {
  const area = page.el("scroll-area");
  assert.ok(area.scrollHeight > area.clientHeight * 2,
    "fixture: the channel doesn't overflow, so there's no scrollback to read in");
  await scrollToGap(page, Math.round((area.scrollHeight - area.clientHeight) / 2));
  await page.settle();
  assert.equal(atBottomOf(area), false, "fixture: the reader is still on the newest line");
  assert.equal(jumpShown(page), true, "fixture: a reader up the list was offered no way back");
  assert.equal(jumpSaysArrived(page), false, "fixture: the jump already says something arrived");
  return area;
}

const jumpLabel = (page) => page.el("jump-newest-label").textContent;

/** Nothing on the jump counts an arrival, although the way down is still offered. */
function assertNoNews(page, what) {
  assert.equal(jumpSaysArrived(page), false, `${what}: the jump says something new arrived`);
  assert.match(jumpLabel(page), /^Newest\b/, `${what}: the jump says "${jumpLabel(page)}"`);
  assert.equal(jumpShown(page), true, `${what}: the reader up the list lost the way back down`);
}

for (const how of ["live", "in a poll"]) {
  test(`\`#3469 system-messages-page\`: a weekly reply arriving ${how} as the newest row in All is drawn, but it isn't news`, async () => {
    // The reply is built last and stands last, below a reader well up the list, so an
    // ordinary message in its place would be counted — the control below is exactly that
    // message, and it's what keeps "no chip" from passing over an arrival that never landed.
    const arrive = async (page, landed) => {
      page.messages = [...page.messages, landed];
      if (how === "live") {
        await deliver(page, page.stream(), sseMessage(landed));
        await page.settle();
        await page.settle();
      } else {
        await pollOnce(page);
      }
    };

    const data = tallData();
    const { page } = await shownPage(data);
    assert.equal(shownIds(page).at(-1), "9214", "fixture: All doesn't end on an ordinary message");
    await inScrollback(page);
    const landed = message({ id: "9301",
      content: longMessage("zram means compressed swap here"), system: STAMP,
      thread: { ...data.record, is_root: false, reply_count: 3 } });
    await arrive(page, landed);
    assert.equal(shownIds(page).at(-1), "9301",
      "the weekly reply isn't standing as the newest row in All");
    assert.equal(rowWithId(page, "9301").getAttribute("data-system"), "true");
    assert.equal(atBottomOf(page.el("scroll-area")), false, "the arrival moved the reader");
    assertNoNews(page, `a weekly reply arriving ${how}`);

    const controlData = tallData();
    const control = await shownPage(controlData);
    await inScrollback(control.page);
    await arrive(control.page, message({ id: "9301",
      content: longMessage("the deploy finished cleanly") }));
    assert.equal(shownIds(control.page).at(-1), "9301",
      "fixture: the ordinary control never reached the list");
    assert.equal(jumpSaysArrived(control.page), true,
      "fixture: an ordinary arrival below the reader isn't offered, so this test can't see one");
    assert.match(jumpLabel(control.page), /^1 new\b/,
      `the control doesn't say exactly one new: "${jumpLabel(control.page)}"`);
  });
}

test("`#3469 system-messages-page`: the toggle itself invents no arrival, whichever way it moves over an old weekly thread at the foot", async () => {
  // An old weekly reply stands newest in both halves. Showing it used to move the arrival
  // baseline onto it and count it as news; hiding it then left the baseline out of the
  // list altogether, which the chip reads as "more arrived than one read holds". Separate
  // pages, so each direction is judged from a reader who was simply reading that way.
  const showing = await systemPage(tallData(true));
  assert.equal(shownIds(showing.page).at(-1), "9214",
    "fixture: the hidden channel doesn't end on an ordinary message");
  await inScrollback(showing.page);
  await moveToggle(showing.page, true);
  assert.deepStrictEqual(shownIds(showing.page).slice(-3), ["9301", "9302", "9303"],
    "the weekly thread didn't come back at the foot, where it stands");
  assert.equal(atBottomOf(showing.page.el("scroll-area")), false,
    "showing infrastructure took the reader to the foot");
  assertNoNews(showing.page, "showing an old weekly thread at the foot");

  const hiding = await shownPage(tallData(true));
  assert.equal(shownIds(hiding.page).at(-1), "9303",
    "fixture: the weekly reply isn't the newest row");
  await inScrollback(hiding.page);
  await moveToggle(hiding.page, false);
  assert.equal(shownIds(hiding.page).at(-1), "9214", "hiding left the weekly thread standing");
  assert.equal(atBottomOf(hiding.page.el("scroll-area")), false,
    "hiding infrastructure took the reader to the foot");
  assertNoNews(hiding.page, "hiding an old weekly thread at the foot");
});

test("`#3469 system-messages-page`: a system row arriving live in a plain channel is drawn at the foot, but it isn't news", async () => {
  // The plain channel has its own arrival path, chip and baseline included, so the
  // threaded half above can't speak for it. The row isn't the reader's own send either —
  // one of those is never counted anyway, and it would let this pass for the wrong reason.
  const tall = async () => {
    const page = await plainPage();
    const messages = Array.from({ length: 14 }, (_unused, i) =>
      message({ id: String(9401 + i), content: longMessage(`ordinary message ${i + 1}`) }));
    await showDiscord(page, messages);
    await inScrollback(page);
    return page;
  };

  const page = await tall();
  const landed = message({ id: "9501",
    content: longMessage("vibe-talk glossary definitions, week of 2026-12-21"), system: STAMP });
  page.messages = [...page.messages, landed];
  await deliver(page, page.stream(), sseMessage(landed));
  await page.settle();
  assert.equal(shownIds(page).at(-1), "9501", "the system row isn't standing at the foot");
  assert.equal(rowWithId(page, "9501").getAttribute("data-system"), "true");
  assert.equal(atBottomOf(page.el("scroll-area")), false, "the arrival moved the reader");
  assertNoNews(page, "a system row arriving in a plain channel");

  const control = await tall();
  const real = message({ id: "9501", content: longMessage("the deploy finished cleanly") });
  control.messages = [...control.messages, real];
  await deliver(control, control.stream(), sseMessage(real));
  await control.settle();
  assert.equal(shownIds(control).at(-1), "9501", "fixture: the ordinary control never reached the list");
  assert.equal(jumpSaysArrived(control), true,
    "fixture: an ordinary arrival below the reader isn't offered, so this test can't see one");
  assert.match(jumpLabel(control), /^1 new\b/,
    `the control doesn't say exactly one new: "${jumpLabel(control)}"`);
});

/** Let a search walk finish, as search.mjs does: each page it reads is a turn of its own. */
async function settleWalk(page) {
  for (let i = 0; i < 40; i += 1) await page.settle();
}

test("`#3469 system-messages-page`: hiding system messages takes down the replies-search note a shown-state walk left", async () => {
  // Built by hand rather than through `repliesPage`, which starts a page nobody has shown
  // infrastructure to. The note says how much a walk examined, and a walk that read under
  // the flag examined a different channel from the one now on screen — but forgetting the
  // search state doesn't clear this note, as it clears each column's own. The note's key
  // is what drops it, so the key has to carry the toggle.
  const page = newPage(new Map([[KEY, "1"]]));
  page.systemMessagesSupported = true;
  threadsHistory(page);
  page.enableAbort();
  await signIn(page);
  await showDiscord(page, page.messages);
  await twoColumns(page);
  assert.equal(page.el("show-system-messages").checked, true, "fixture: the switch isn't on");

  await search(page, "kestrel");
  await page.settle();
  const control = page.el("side-search-replies");
  assert.equal(control.hidden, false, "fixture: the cards offer no replies walk");
  assert.equal(page.el("side-replies-note").hidden, true, "fixture: a note stands before any walk");
  await control.click();
  await settleWalk(page);
  // Nothing in this channel says the word, so the walk runs its whole bound and the note
  // is the only thing it leaves behind.
  assert.equal(page.el("side-replies-note").hidden, false, "the walk left no note to judge");
  assert.match(page.el("side-replies-note").textContent,
    /^No more threads match in 20 older messages from vibe-talk, back to /);
  assert.ok(page.pagesServed.some((path) => path.includes("before=") &&
      path.includes("include_system=true")),
    "fixture: the walk didn't read its older pages under the flag");

  await moveToggle(page, false);
  await page.settle();
  assert.equal(page.el("side-replies-note").hidden, true,
    "the note still describes what a shown-state walk examined");
  assert.equal(page.el("side-replies-note").textContent, "");
  // The search itself is still the reader's, and the cards still offer the walk: the note
  // went because it stopped being true, not because the search closed under it.
  assert.equal(page.el("search-field").hidden, false, "hiding closed the search");
  assert.equal(page.el("search-field").value, "kestrel");
  assert.equal(control.hidden, false, "the cards no longer offer to search their replies");
});

test("`#3469 system-messages-page`: a reply that lands after the reader moved channels still sends its dismissal, and the chat service isn't asked for a Done the server stored nothing for", async () => {
  // The same-channel path reconciles a short answer, so `doneSaved` refuses the upstream
  // half there. Off screen there are no local sets to reconcile, and the cross-channel
  // path used to answer "saved" whatever the server stored — which asked the chat
  // service to move its marker for infrastructure, on the strength of a Done nobody made.
  // The reply here joins no thread (a plain channel, an edge only), so nothing surfaces
  // the weekly root, and the server drops its id from the named dismissal.
  const run = async (system) => {
    const page = newPage(new Map([[KEY, "1"]]));
    page.systemMessagesSupported = true;
    page.upstreamReadMarkSupported = true;
    page.channels = [{ ...CHANNEL }, { ...OTHER_CHANNEL }];
    const here = system
      ? message({ id: "3100000000000000001", channel_id: CHANNEL.id,
        content: "vibe-talk glossary definitions, week of 2026-12-21", system: STAMP, ...OWN })
      : message({ id: "3100000000000000001", channel_id: CHANNEL.id, content: "answer me" });
    const there = message({ id: "3100000000000000002", channel_id: OTHER_CHANNEL.id,
      content: "elsewhere" });
    serveByChannel(page, { [CHANNEL.id]: [here], [OTHER_CHANNEL.id]: [there] });
    await signIn(page);
    // `page.messages` is what the fake server holds, dismissal rule included, so the
    // stamped root stands there even though each channel's page is served by channel.
    await showDiscord(page, [here]);
    assert.ok(page.requests.some((path) => /\/page\?.*include_system=true/.test(path)),
      "fixture: the shown channel's page read didn't ask for system traffic");
    assert.equal(rowWithId(page, here.id).getAttribute("data-system"),
      system ? "true" : "false", "fixture: the answered row isn't the kind this run is about");
    const finish = delayedReply(page);
    await replyButton(rowWithId(page, here.id)).click();
    await page.el("reply-text").setValue("on it");
    const sending = page.el("reply-send").click();
    await page.settle();
    // An edge only: no thread is joined, so the server surfaces nothing when it lands.
    assert.equal(page.repliesPosted.at(-1).body.reply_to, here.id);
    assert.equal(page.repliesPosted.at(-1).body.thread_id, undefined,
      "fixture: the plain reply joined a thread, which would have surfaced it");
    await readChannel(page, OTHER_CHANNEL.id);
    assert.deepStrictEqual(shownIds(page), [there.id], "fixture: the reader didn't move away");
    finish(json(200, { posted: message({ id: "3100000000000000003", channel_id: CHANNEL.id,
      content: "on it", reply_to: here.id }) }));
    await sending;
    await page.settle();
    await page.settle();
    return { page, here, there };
  };

  const { page, here, there } = await run(true);
  // The dismissal still goes, to the reply's own channel: the page doesn't decide from a
  // stamp that may be stale, and the server's answer is what settles it.
  assert.deepStrictEqual(page.dismissCalls, [{ messages: [here.id] }],
    "the cross-channel dismissal wasn't sent at all");
  assert.ok(page.requests.includes(`POST /api/v1/channels/${encodeURIComponent(CHANNEL.id)}/dismiss`),
    "the Done went to another channel than the reply's");
  assert.equal(page.dealtWith.has(here.id), false,
    "fixture: the server stored infrastructure as Done");
  assert.deepStrictEqual(page.upstreamReadCalls, [],
    "the chat service was asked to move its marker for a Done nobody saved");
  assert.equal(rowWithId(page, there.id).getAttribute("data-archived"), "false",
    "a message of this channel was marked");
  assert.equal(page.el("undo-dismiss").hidden, true,
    "an Undo here would put back a message of this channel");

  // The control, the same walk over an ordinary message: the server stores it, and the
  // chat service is asked, for the reply's channel rather than the one on screen.
  const control = await run(false);
  assert.deepStrictEqual(control.page.dismissCalls, [{ messages: [control.here.id] }]);
  assert.equal(control.page.dealtWith.has(control.here.id), true,
    "fixture: the ordinary Done wasn't stored, so this control can't see the mark");
  assert.deepStrictEqual(control.page.upstreamReadCalls,
    [{ message_id: control.here.id, after_reply: true }],
    "an ordinary cross-channel reply didn't move the chat service's marker");
  assert.deepStrictEqual(control.page.upstreamReadPaths,
    [`/api/v1/channels/${encodeURIComponent(CHANNEL.id)}/upstream-read`]);
});

test("`#3469 system-messages-page`: answering a system row under the bookmark line slides nothing and offers no Undo, while Through here on that boundary keeps its slide", async () => {
  // The bookmark's slide is staged with the optimistic Done and queued behind its write,
  // and the write succeeding used to be verdict enough. A named dismissal the server
  // answered short isn't a Done at all, though: without the reconciliation's say, the
  // line slid past work nobody dealt with, and no Undo offer was left to return it.
  const replyUnderLine = async (system) => {
    const page = newPage(new Map([[KEY, "1"]]));
    page.systemMessagesSupported = true;
    page.serveBookmark = true;
    await signIn(page);
    await showDiscord(page, plainChannel(system));
    assert.equal(rowWithId(page, "9202").getAttribute("data-system"),
      system ? "true" : "false", "fixture: the row under the line isn't the kind this run is about");
    await bookmarkRow(page, "9202");
    assert.deepStrictEqual(bookmarkAt(page), { id: "9202", place: "above" },
      "fixture: the line doesn't stand above the row about to be answered");
    const calls = page.bookmarkCalls.length;
    const kept = { ...page.bookmark, anchor: { ...page.bookmark.anchor } };
    // Hold the dismissal on the wire, so the staged slide is seen before the server's
    // answer decides it. Without this the system run could pass on a slide that never
    // staged, and the reconciliation's verdict would have nothing to cancel.
    let release = null;
    page.inboxWriteHook = async (kind) => {
      if (kind !== "dismiss") return undefined;
      await new Promise((resolve) => { release = resolve; });
      return undefined;
    };
    await replyAndSend(page, "9202", "thanks for that");
    await page.settle();
    await page.settle();
    assert.ok(release, "fixture: the reply's dismissal never reached the wire");
    assert.deepStrictEqual(bookmarkAt(page), { id: "9203", place: "above" },
      "fixture: no slide staged with the optimistic Done, so nothing here can be cancelled");
    assert.equal(page.bookmarkCalls.length, calls,
      "fixture: the slide went out ahead of the dismissal it rides on");
    page.inboxWriteHook = null;
    release();
    await page.settle();
    await page.settle();
    // An edge only, again: the post joined no thread, so it surfaced nothing.
    assert.equal(page.repliesPosted.at(-1).body.reply_to, "9202");
    assert.equal(page.repliesPosted.at(-1).body.thread_id, undefined);
    return { page, calls, kept };
  };

  const { page, calls, kept } = await replyUnderLine(true);
  assert.deepStrictEqual(page.dismissCalls, [{ messages: ["9202"] }],
    "the reply's dismissal wasn't sent, so no short answer ever came back");
  assert.equal(page.dealtWith.has("9202"), false, "fixture: the server stored infrastructure");
  assert.equal(rowWithId(page, "9202").getAttribute("data-archived"), "false",
    "the row stayed Done after the server stored nothing for it");
  assert.equal(page.bookmarkCalls.length, calls,
    "the bookmark's slide was sent for a Done nobody made");
  assert.deepStrictEqual(page.bookmark, kept, "the server's anchor moved past infrastructure");
  assert.deepStrictEqual(bookmarkAt(page), { id: "9202", place: "above" },
    "the line didn't come back to where the reader left it");
  assert.equal(page.el("undo-dismiss").hidden, true,
    "nothing was stored, so an Undo offer would be an Undo of nothing");

  // The control: the same layout with an ordinary row under the line slides as it always
  // did, conditionally, to the next message still to read.
  const control = await replyUnderLine(false);
  assert.deepStrictEqual(control.page.dismissCalls, [{ messages: ["9202"] }]);
  assert.equal(control.page.dealtWith.has("9202"), true);
  assert.equal(control.page.bookmarkCalls.length, control.calls + 1,
    "fixture: an ordinary answered row under the line slid nothing");
  const slide = control.page.bookmarkCalls.at(-1);
  assert.deepStrictEqual([slide.method, slide.body.message_id, slide.body.place, slide.ifRevision],
    ["PUT", "9203", "above", control.kept.revision],
    "the ordinary slide didn't go to the next message still to read, conditionally");
  assert.deepStrictEqual(bookmarkAt(control.page), { id: "9203", place: "above" });
  assert.equal(control.page.el("undo-dismiss").hidden, false);

  // The live bulk path keeps its slide. Bankruptcy's `through` body has had no control
  // since `#1168` took Hide read away, so there's no honest press that reaches the
  // guard's through branch from here; Through here is the bulk act a reader can still
  // make, and it names the ordinary ids itself, which is why its answer isn't short.
  // With the system row as the boundary, the slide the short answer cancelled above has
  // to go now: the guard answers what the server stored, not what the stretch held.
  const swept = newPage(new Map([[KEY, "1"]]));
  swept.systemMessagesSupported = true;
  swept.serveBookmark = true;
  await signIn(swept);
  await showDiscord(swept, plainChannel(true));
  await bookmarkRow(swept, "9201");
  const sweptCalls = swept.bookmarkCalls.length;
  const sweptKept = { ...swept.bookmark, anchor: { ...swept.bookmark.anchor } };
  await throughHere(swept, "9202");
  await swept.settle();
  assert.deepStrictEqual(swept.dismissCalls, [{ messages: ["9201"] }],
    "Through here named the system boundary, or marked nothing at all");
  assert.equal(swept.dealtWith.has("9201"), true);
  assert.equal(swept.dealtWith.has("9202"), false);
  assert.equal(swept.bookmarkCalls.length, sweptCalls + 1,
    "a bulk Done the server took whole lost its slide to the traffic in its stretch");
  const sweptSlide = swept.bookmarkCalls.at(-1);
  assert.deepStrictEqual(
    [sweptSlide.method, sweptSlide.body.message_id, sweptSlide.body.place, sweptSlide.ifRevision],
    ["PUT", "9203", "above", sweptKept.revision],
    "the slide didn't land on the next message still to read, conditionally");
  assert.deepStrictEqual(bookmarkAt(swept), { id: "9203", place: "above" });
  assert.equal(swept.el("undo-dismiss").hidden, false, "what Through here took can't be undone");
});

test("`#3469 system-messages-page`: a pin answer landing after the hidden list, at the write's own revision, puts nothing back — and a refused unpin's rollback doesn't either", async () => {
  // Writes aren't epoch-guarded the way reads are, and hiding re-binds the store to the
  // same channel, so a pin already on the wire passes the channel check when it answers.
  // The revision is what makes it stick: the hidden list landed after the server took
  // the write, so it already carries the write's revision, and nothing would ever read
  // the pin away again. `holdPinAnswers` is the half that matters — a request parked
  // before it's applied would leave the hidden list at the old revision, and releasing
  // it would re-read everything right.
  const { page } = await shownPage();
  page.holdPinAnswers = true;
  const row = rowWithId(page, "9102");
  await rowMoreButton(row).click();
  await pinItem(row).click();
  await page.settle();
  assert.deepStrictEqual(page.pinCalls.map((call) => [call.method, call.id]), [["PUT", "9102"]],
    "fixture: the pin write never went out");
  assert.equal(page.pinned.has("9102"), true, "fixture: the server hasn't taken the write yet");
  const written = page.pinsRevision;
  assert.equal(page.pendingPinAnswers.length, 1, "fixture: the write's answer isn't held");
  assert.equal(pinChip(row).hidden, false, "the pin didn't show on the row at once");
  await showPinned(page);
  await page.settle();
  assert.deepStrictEqual(pinnedIds(page), ["9102"],
    "fixture: the provisional pin isn't in the Pinned filter this test then hides");

  const reads = page.pinReads;
  await moveToggle(page, false);
  assert.ok(page.pinReads > reads, "hiding didn't read the pins again");
  assert.equal(page.pinsRevision, written,
    "fixture: the hidden list isn't at the write's revision, so a later read could save this");
  assert.ok(!page.requests.filter((path) => path.includes("/pins")).at(-1).includes("include_system"),
    "fixture: the list that landed meanwhile still asked for system traffic");
  assert.deepStrictEqual(pinnedIds(page), [], "hiding left the pinned envelope standing");

  const settled = page.pinReads;
  page.holdPinAnswers = false;
  page.pendingPinAnswers.splice(0).forEach((release) => release());
  await page.settle();
  await page.settle();
  assert.deepStrictEqual(pinnedIds(page), [],
    "the pin answer put hidden infrastructure back in the Pinned filter");
  assert.equal(page.pinReads, settled,
    "the answer bought a re-read, which is the only thing that could have hidden it again");
  assert.equal(page.pinned.has("9102"), true, "hiding threw the server's pin away");
  // Shown again, the pin is simply there: judged by the state standing as an answer
  // lands, not by a generation that would have kept it out for good.
  await moveToggle(page, true);
  assert.deepStrictEqual(pinnedIds(page), ["9102"],
    "the pin didn't come back where the reader asked for the traffic again");
  const pinned = page.el("pinned-log").children[0];
  assert.equal(pinned.getAttribute("data-system"), "true");

  // The rollback twin, the same door from the other side: an unpin the server refuses
  // puts back what was held before it, and what was held was a system pin nobody may
  // see now. The request is parked before it's applied here, because a refusal is a
  // write the server never took.
  const twin = await shownPage();
  await tapPin(twin.page, rowWithId(twin.page, "9102"));
  await showPinned(twin.page);
  await twin.page.settle();
  assert.deepStrictEqual(pinnedIds(twin.page), ["9102"], "fixture: the envelope isn't pinned");
  twin.page.holdPinWrites = true;
  const held = twin.page.el("pinned-log").children[0];
  await rowMoreButton(held).click();
  await pinItem(held).click();
  await twin.page.settle();
  assert.equal(twin.page.pinCalls.at(-1).method, "DELETE", "fixture: no unpin went out");
  assert.equal(twin.page.pendingPinWrites.length, 1, "fixture: the unpin isn't held");
  await moveToggle(twin.page, false);
  assert.deepStrictEqual(pinnedIds(twin.page), [], "hiding left the pin standing");
  const twinReads = twin.page.pinReads;
  twin.page.pinFailure = { status: 503, error: "storage_error", detail: "the disk is full" };
  twin.page.holdPinWrites = false;
  twin.page.pendingPinWrites.splice(0).forEach((release) => release());
  await twin.page.settle();
  await twin.page.settle();
  assert.match(twin.page.el("status").textContent, /was not unpinned: the disk is full/,
    "fixture: the unpin wasn't refused, so no rollback ever ran");
  assert.deepStrictEqual(pinnedIds(twin.page), [],
    "a refused unpin's rollback restored a pin the reader had hidden");
  assert.equal(twin.page.pinReads, twinReads, "the rollback bought a re-read to hide behind");
  assert.equal(twin.page.pinned.has("9102"), true,
    "fixture: the refused unpin took the server's pin away");
  twin.page.pinFailure = null;
  await moveToggle(twin.page, true);
  assert.deepStrictEqual(pinnedIds(twin.page), ["9102"],
    "the pin the server kept didn't come back with the traffic");
});

test("`#3469 system-messages-page`: a toggle another device moved while this page was in a pocket starts a flagged stream that closes on the same policy, then resumes from its own cursor", async () => {
  // Settings sync still ticks while hidden — that's its backstop job — so a synced
  // toggle can arrive with the stream long closed and its close timer spent. A stream
  // started then has to re-arm that timer where streams start, or the pocketed page
  // keeps a radio-waking keep-alive for as long as it stays hidden, which is the whole
  // of what `#226` closed it for. The arrival here is the sync timer's re-read rather
  // than a stream frame, because a closed stream carries no frames.
  const { page } = await systemPage(weeklyData(), new Map(), (p) => {
    p.clientSettingsSupported = true;
  });
  await page.settle();
  assert.deepStrictEqual(shownIds(page), ["9101", "9105"]);
  assert.ok(page.clientSettingsCalls.some((call) => call.method === "GET"),
    "fixture: the settings sync never started");
  assert.doesNotMatch(page.streamOpens.at(-1).path, /include_system/);
  const first = page.stream();
  const opens = page.streamOpens.length;

  await page.setVisibility("hidden");
  assert.equal(page.expireTimers(LIVE_HIDDEN_CLOSE_MS), 1,
    "a hidden page kept its stream with nothing listening");
  // The reader lets go at its next chunk, the keep-alive being the one that comes.
  first.push(": keep-alive\n\n");
  await page.settle();
  assert.equal(first.cancels, 1, "fixture: the first stream was never closed");

  // Another device turns the switch on, straight into the server's document with a
  // newer stamp, as its own PUT would have left it.
  page.clientSettingsAt += 1;
  page.clientSettings.set(KEY, { value: "1", updated_ms: page.clientSettingsAt });
  const gets = page.clientSettingsCalls.filter((call) => call.method === "GET").length;
  // Passes until the whole-document re-read comes due. Each pass re-arms the next only
  // once it ends, so the timer has to be expired and settled one pass at a time; a pass
  // that finds no timer armed would make this loop prove nothing.
  for (let pass = 0; pass <= SETTINGS_REREAD_PASSES; pass += 1) {
    assert.equal(page.expireTimers(SETTINGS_SYNC_MS), 1,
      `the settings sync wasn't still ticking while hidden (pass ${pass})`);
    await page.settle();
    await page.settle();
  }
  assert.ok(page.clientSettingsCalls.filter((call) => call.method === "GET").length > gets,
    "fixture: no re-read ever came due, so the toggle arrived some other way");
  assert.equal(page.el("show-system-messages").checked, true,
    "the synced toggle didn't reach a hidden page");
  assert.deepStrictEqual(shownIds(page), ["9101", "9102", "9103", "9104", "9105"],
    "the arrival didn't read the channel again under the flag");
  assert.equal(page.streamOpens.length, opens + 1, "the toggle didn't start a fresh stream");
  assert.match(page.streamOpens.at(-1).path, /\/stream\?include_system=true$/,
    "the stream a pocketed page started doesn't carry the traffic just asked for");
  assert.equal(page.streamOpens.at(-1).lastEventId, null,
    "the fresh stream resumed a cursor drawn under the other flag");

  // News on that stream, so its own cursor is a real one to resume from. Hidden, a live
  // message goes into the store and no further.
  const flaggedStream = page.stream();
  assert.notEqual(flaggedStream, first);
  const arrived = message({ id: "9106", content: "posted while the page was in a pocket" });
  page.messages = [...page.messages, arrived];
  await deliver(page, flaggedStream, sseMessage(arrived));
  await page.settle();

  // The policy itself: the same wait closes this stream too, although no visibility
  // change ever armed a timer for it.
  assert.equal(page.expireTimers(LIVE_HIDDEN_CLOSE_MS), 1,
    "a stream started in a pocket outlived the policy that closed its predecessor");
  flaggedStream.push(": keep-alive\n\n");
  await page.settle();
  assert.equal(flaggedStream.cancels, 1, "the flagged stream wasn't closed");
  assert.equal(page.streamOpens.length, opens + 1, "closing it started another stream");

  page.setClock(page.clock() + LIVE_HIDDEN_CLOSE_MS);
  await page.setVisibility("visible");
  await page.settle();
  await page.settle();
  await page.settle();
  assert.equal(page.streamOpens.length, opens + 2, "coming back didn't take the stream up again");
  assert.match(page.streamOpens.at(-1).path, /\/stream\?include_system=true$/,
    "the resumed stream lost the flag its cursor was drawn under");
  assert.equal(page.streamOpens.at(-1).lastEventId, "9106",
    "the stream came back from its tail, not from the last event the flagged one saw");
  assert.ok(shownIds(page).includes("9102"), "coming back lost the thread the toggle brought");
  assert.ok(shownIds(page).includes("9106"), "what arrived in the pocket never showed");
  // And no close timer is left armed over a page in sight.
  assert.equal(page.expireTimers(LIVE_HIDDEN_CLOSE_MS), 0,
    "a visible page still holds the hidden close timer");
});

test("`#3469 system-messages-page`: a capability that arrives on a manual retry owes the channel its flagged read and its pins, with no poll in between", async () => {
  // An offline reopen spends its read before client-config
  // has said anything, and `oweChannelRead` then refuses, so sign-in alone would
  // leave the channel as it stands until the next poll. The late capability is
  // the toggle moving, and it has to owe that read itself.
  const { page: first, data } = await shownPage();
  assert.deepStrictEqual(shownIds(first), ["9101", "9102", "9103", "9104", "9105"],
    "fixture: the first page doesn't stand shown in the threaded channel");
  const page = reloadWith(first.storage, data.messages, (p) => {
    p.threadingSupported = true;
    p.systemMessagesSupported = true;
    p.threads = data.threads;
    // A pin made on another device, and no revision on any channel read. With the
    // Pinned filter shut, nothing else in this flow asks for the list, so a pin
    // standing below is the toggle's own `ensurePins` and not a read's revision.
    p.pinned.set("9102", storedPin(data.messages[1]));
    p.servePinsRevision = false;
    p.onlineConfig = p.clientConfig;
    p.onlineTimeline = p.timeline;
    p.clientConfig = offline;
    p.timeline = offline;
  });
  await reopenedChannel(page);
  await page.settle();
  // No list at all, and no capability yet: a load with the switch on drops every
  // restored cover, since the device never saved a system row and a cover would
  // claim a stretch missing exactly those. That's the stated price until a read
  // lands, and it's what makes a retry that read nothing leave a blank channel
  // rather than a stale one.
  assert.deepStrictEqual(shownIds(page), [],
    "fixture: the offline reopen drew a list no cover proves");
  assert.ok(page.timelineCalls.length > 0,
    "fixture: the offline reopen spent no read, so sign-in would owe one anyway");
  assert.equal(page.el("show-system-messages").disabled, true,
    "fixture: a capability arrived while the server was offline");
  assert.equal(page.pinReads, 0, "fixture: something read the pins before the capability");

  // Back online by hand. The box is empty, so Save retries the saved token, and
  // no timer is expired anywhere below: a read that needed the poll wouldn't be
  // here to assert on.
  page.clientConfig = page.onlineConfig;
  page.timeline = page.onlineTimeline;
  const reads = page.timelineCalls.length;
  const requests = page.requests.length;
  assert.equal(page.el("api-token").value, "", "fixture: the token box isn't empty");
  await page.el("save-token").click();
  await page.settle();
  await page.settle();
  const sent = page.timelineCalls.slice(reads);
  assert.equal(sent.length, 1,
    `the manual retry made ${sent.length} timeline reads, so the channel would wait for the next poll or be read twice: ${sent}`);
  assert.match(sent[0], /reason=enter&include_system=true$/,
    "the retry's read wasn't the whole flagged one the reopen owed");
  assert.deepStrictEqual(shownIds(page), ["9101", "9102", "9103", "9104", "9105"],
    "the late capability didn't bring the weekly thread back");
  assert.equal(page.el("show-system-messages").checked, true);
  assert.equal(page.el("show-system-messages").disabled, false);
  // And the pins, under the same flag, although no read carried a revision to
  // ask from.
  assert.ok(page.requests.slice(requests)
    .some((path) => path.includes("/pins?include_system=true")),
    `the late capability didn't read the pins: ${page.requests.slice(requests)}`);
  assert.equal(rowWithId(page, "9102").getAttribute("data-pinned"), "true",
    "the pin another device made isn't standing on the weekly root");
});

test("`#3469 system-messages-page`: the UI record keeps a system thread's id and nothing of its summary", async () => {
  // The message cache never held the rows, but the record's
  // chosen view carried the open thread's summary whole, root and all — so
  // "never enter" was false for as long as the switch stood on. The one write
  // every choice passes strips it now.
  const { page } = await shownPage();
  assert.notEqual(page.el("screen-main").getAttribute("data-columns"), "two",
    "fixture: the thread isn't being opened in one column");
  await pickThread(page, "main");
  await threadBadge(rowWithId(page, "9102")).click();
  await page.settle();
  assert.equal(page.el("thread-select").value, `thread:${WEEKLY}`,
    "fixture: the weekly thread didn't open with the switch on");
  assert.deepStrictEqual(shownIds(page), ["9102", "9103", "9104"]);

  const record = savedUiState(page);
  const choice = record.channels.find((entry) => entry.channel === CHANNEL.id);
  assert.ok(choice, `the record holds no choice for the channel: ${JSON.stringify(record)}`);
  assert.equal(choice.channelView, "thread");
  // The id and its origin stay, since an id isn't a row and a layout round trip
  // in this page should still come back to the thread.
  assert.equal(choice.thread.id, WEEKLY, "the record lost the thread's id with its summary");
  assert.equal(choice.thread.origin, "main");
  assert.equal(choice.thread.summary, null,
    "the UI record kept the system thread's summary");
  // Nothing of it anywhere in the record either, in either spelling: the stamp
  // and the root's own words are what the summary carried.
  const encoded = JSON.stringify(record);
  assert.ok(!encoded.includes("glossary_definitions"),
    "the server's stamp is still in the UI record");
  assert.ok(!encoded.includes("vibe-talk glossary definitions, week of 2026-12-21"),
    "the weekly root's text is still in the UI record");
});

/** A fresh page arriving on a link to thread `id`, over `data` and nothing cached. */
async function linkedPage(data, id) {
  const page = newPage(new Map(), SCRIPT, (p) => {
    p.enableHistory();
    p.setAddress({ search: `?c=${CHANNEL.id}&v=thread&t=${encodeURIComponent(id)}` });
  });
  page.threadingSupported = true;
  page.systemMessagesSupported = true;
  page.threads = data.threads;
  page.messages = data.messages;
  await signIn(page);
  await showDiscord(page, data.messages);
  return page;
}

/** The weekly thread with an ordinary thread beside it. */
function weeklyBesideReal() {
  const data = weeklyData();
  const real = { id: "spaces/A/threads/real", root_message_id: "9106", is_root: true,
    reply_count: 1, reply_count_exact: true };
  data.messages.push(
    message({ id: "9106", content: "a real question", thread: real }),
    message({ id: "9107", content: "a real answer", thread: { ...real, is_root: false } }));
  data.threads.push({ id: real.id, root: data.messages.at(-2), title: "A real question",
    reply_count: 1, reply_count_exact: true, updated_at: data.messages.at(-1).timestamp });
  return { data, real: real.id };
}

test("`#3469 system-messages-page`: a link to a hidden thread shows the channel, and a link to an ordinary thread never cached still opens it", async () => {
  // Before the read, a hidden weekly thread, a deleted one
  // and an ordinary one this device has never cached all look the same, which is
  // why the fallback waits for the cover a fresh empty answer makes. Both links
  // here arrive over an empty store, so neither thread is known in advance.
  const { data, real } = weeklyBesideReal();
  const hidden = await linkedPage(data, WEEKLY);
  await untilDeepLink(hidden, () =>
    /Show system messages/.test(hidden.el("status").textContent));
  // The channel's default, which is All where the provider has threads, holding
  // exactly what an unflagged read sends.
  assert.equal(hidden.el("thread-select").value, "flat",
    "the link left the reader standing in an empty thread");
  assert.equal(hidden.el("thread-heading").hidden, true);
  assert.deepStrictEqual(shownIds(hidden), ["9101", "9105", "9106", "9107"],
    "the channel the link fell back to isn't drawn, or drew the hidden thread");
  // The route named the hidden case in its notice, so the page relays that
  // rather than calling the thread unavailable (`#3469` review): the reader
  // learns which switch opens it, which "isn't available" never told them.
  assert.equal(hidden.el("status").textContent,
    'System thread: turn on "Show system messages" to open it. Showing the channel instead.',
    "the fallback dropped what the server named");

  // The control, and the common case the fallback mustn't break: the same empty
  // store, an ordinary thread nobody here has cached.
  const fresh = weeklyBesideReal();
  const opened = await linkedPage(fresh.data, fresh.real);
  await untilDeepLink(opened, () =>
    !opened.el("thread-heading").hidden && Boolean(rowWithId(opened, "9107")));
  await opened.settle();
  assert.equal(opened.el("thread-select").value, `thread:${real}`,
    "a link to an ordinary uncached thread didn't open it");
  assert.equal(opened.el("thread-heading").hidden, false);
  assert.deepStrictEqual(shownIds(opened), ["9106", "9107"]);
  assert.doesNotMatch(opened.el("status").textContent, /isn't available here|System thread/,
    "an ordinary thread met the empty thread's sentence");
});

test("`#3469 system-messages-page`: a transcript day marks its system reference, offers Close rather than Done, and loses it when the reader hides it", async () => {
  // The day route is flagged, and the server stamps a shown reference
  // to its definition answer precisely because that reference is how
  // infrastructure reached this view unmarked.
  const { page } = await shownPage(weeklyData(), (p) => {
    nameTranscriptDay(p);
    p.transcriptChunks = [
      { id: "c1", timestamp: "2026-11-15T12:00:00Z",
        content: "a chunk of the day", author: "coordx" },
      { id: "s1", timestamp: "2026-11-15T12:01:00Z",
        content: "kvm means the kernel virtual machine here", author: "coordx",
        sent_vestigial: true, system: STAMP, thread: { id: WEEKLY, system: STAMP } },
      { id: "s2", timestamp: "2026-11-15T12:02:00Z",
        content: "an ordinary message the agent sent", author: "coordx",
        sent_vestigial: true, thread: { id: "spaces/A/threads/real" } },
    ];
  });
  await chooseMode(page, "transcripts");
  await page.settle();
  await openTranscriptDay(page);
  const chunk = (id) => page.el("transcripts-log").children
    .find((row) => row.getAttribute("data-transcript-message") === id);
  const buttons = (row) => row.descendants()
    .filter((node) => node.tagName === "button").map((node) => node.textContent);
  // Collapsed: marked in words where it stands, and the ordinary sent card
  // beside it wears no chip, words included.
  assert.ok(chunk("s1"), "fixture: the day doesn't hold the stamped reference");
  assert.equal(chunk("s1").getAttribute("data-system"), "true");
  assert.deepStrictEqual(systemChipOf(chunk("s1")), [false, "System"],
    "the collapsed reference doesn't say System");
  assert.equal(chunk("s1").getAttribute("aria-expanded"), "false");
  assert.equal(chunk("s2").getAttribute("data-system"), "false");
  assert.deepStrictEqual(systemChipOf(chunk("s2")), [true, ""]);

  // Expanded, the card keeps its mark in the meta line. Close folds it back;
  // there was never a Done here, and infrastructure shouldn't meet that word.
  await chunk("s1").click();
  await page.settle();
  assert.equal(chunk("s1").getAttribute("aria-expanded"), "true",
    "fixture: the sent card didn't expand");
  assert.equal(chunk("s1").getAttribute("data-system"), "true");
  assert.deepStrictEqual(systemChipOf(chunk("s1")), [false, "System"],
    "the expanded card lost its System chip");
  assert.deepStrictEqual(buttons(chunk("s1")), ["Thread", "Reply", "Close"],
    "the expanded card offers Done, or lost Thread and Reply");
  const close = chunk("s1").descendants()
    .find((node) => node.tagName === "button" && node.textContent === "Close");
  await close.dispatch("click", { stopPropagation() {} });
  await page.settle();
  assert.equal(chunk("s1").getAttribute("aria-expanded"), "false",
    "Close didn't fold the card back");
  assert.deepStrictEqual(page.dismissCalls, [], "Close dismissed something");

  // Hiding rereads the open day whole under the new flag, so the reference
  // goes and the rest of the day stays.
  const requests = page.requests.length;
  await moveToggle(page, false);
  assert.ok(page.requests.slice(requests)
    .some((path) => path.includes("/transcripts/") && !path.includes("include_system")),
    `the open day wasn't read again unflagged: ${page.requests.slice(requests)}`);
  assert.equal(chunk("s1"), undefined, "hiding left the system reference in the day");
  assert.ok(chunk("c1") && chunk("s2"), "hiding took the rest of the day with it");
  assert.equal(page.el("transcripts-day").hidden, false, "hiding closed the day");
  assert.deepStrictEqual(page.dismissCalls, []);
});

test("`#3469 system-messages-page`: hiding the only thread stops All claiming top-level messages, even on a dated answer, while an ordinary thread beside it keeps that wording", async () => {
  // A dated answer's `has_threads: false` is deliberately not believed,
  // so the read after the toggle can't settle presence — hiding has to, and
  // only where nothing held still proves an ordinary thread. What's at stake is
  // the search sentence: All went on describing top-level messages with replies
  // behind them in a channel whose only thread had just gone.
  const hiddenOnADatedAnswer = async (data) => {
    const { page } = await shownPage(data);
    assert.equal(page.el("thread-select").value, "flat",
      "fixture: the reader isn't standing in All, where the wording is decided");
    const standard = page.timeline;
    page.timeline = async (path, options) => {
      const response = await standard(path, options);
      const { delta: _delta, ...newest } = JSON.parse(await response.text());
      // From the server's own copy, older history behind it. The copy says the
      // channel holds no thread in both cases here; believing that is exactly
      // what the fold refuses, which is what leaves presence to the toggle.
      return json(200, { ...newest, has_threads: false, has_more: true,
        next_before: "vt-served.more",
        as_of: new Date(page.clock() - 5 * 60_000).toISOString(),
        refresh_failed: "The chat service is limiting how fast it can be read." });
    };
    await moveToggle(page, false);
    assert.ok(!shownIds(page).includes("9102"), "fixture: hiding left the weekly thread standing");
    await search(page, "kestrelzzz");
    await page.settle();
    return page;
  };

  const only = await hiddenOnADatedAnswer(weeklyData());
  const said = only.el("search-empty").textContent;
  assert.match(said, /^Searched 2 messages in this browser, a complete history back to .+ \(no gaps\)\. None match\.$/,
    `All didn't describe the history it holds: ${said}`);
  assert.doesNotMatch(said, /top-level/,
    "All still claims top-level messages in a channel whose only thread went");
  assert.equal(savedCache(only).scopes[CHANNEL.id].hasThreads, false,
    "the device cache saved a thread presence nothing held supports");

  // The control: the same dated answer, saying the same false, with an ordinary
  // thread still held. Presence stands, so All describes its top-level messages
  // and the replies behind them, as it should.
  const beside = await hiddenOnADatedAnswer(weeklyBesideReal().data);
  const kept = beside.el("search-empty").textContent;
  assert.match(kept, /^Searched 4 messages in this browser: every top-level message back to .+ \(no gaps\), and every reply in their thread\. None match\.$/,
    `an ordinary thread beside the weekly one lost the top-level wording: ${kept}`);
  assert.equal(savedCache(beside).scopes[CHANNEL.id].hasThreads, true,
    "hiding cleared a thread presence the held rows still prove");
});

// --- `#3469` second review: the surfaces the first cut reasoned about rather than reaching ---

test("`#3469 system-messages-page`: a same-channel far search card wears the chip and offers no Done", async () => {
  // The quoted hit was tested and the in-channel one was reasoned about: the
  // comment said the dress pass marks a real card, and the render pass
  // deliberately never dresses a placed hit (`#2422`). A weekly card placed
  // among the loaded rows therefore had no chip, a visible Done, and no
  // `data-system` for `e`, Shift+E, the unread keys or the sweep to read —
  // the central dismissal filter caught the id, and every guard in front of
  // it was bypassed. The row is marked where it's built now.
  const { page } = await shownPage(weeklyData(), (p) => {
    p.messageCache = messageCacheStatus();
  });
  const far = [
    message({ id: "9001", content: "an old kestrel by the weir", timestamp: "2026-08-02T09:00:00Z" }),
    message({ id: "9002", content: "kestrel means the small falcon here", system: STAMP,
      timestamp: "2026-08-03T09:00:00Z",
      thread: { id: "spaces/A/threads/weekly-old", root_message_id: "9002", is_root: true,
        reply_count: 0, reply_count_exact: true, system: STAMP }, ...OWN }),
  ];
  page.serverSearch = async () => json(200, {
    hits: far,
    scopes: [{ channel: CHANNEL, state: "searched", examined: 120,
      searched_back_to_ms: Date.parse("2026-08-01T12:00:00Z"),
      held_from_ms: Date.parse("2026-08-01T12:00:00Z"), top_level_only: true, whole: false,
      expanding: true, capped: 0, partial: 0, withheld: 0, stale: 0 }],
    upstream: "none", untrusted_content_notice: "third-party text" });
  await search(page, "kestrel");
  await page.settle();
  page.expireTimers(sourceConstant("SERVER_SEARCH_DELAY_MS"));
  await page.settle();
  const placed = page.el("discord-log").children
    .filter((li) => li.getAttribute("data-server-hit"));
  assert.deepStrictEqual(placed.map((li) => [li.getAttribute("data-id"), li.getAttribute("data-server-hit")]),
    [["9001", "card"], ["9002", "card"]],
    "fixture: the same-channel hits aren't cards in the timeline");
  const [ordinary, weekly] = placed;
  assert.equal(weekly.getAttribute("data-system"), "true",
    "a far weekly card carries no data-system, so no guard can read it");
  assert.deepStrictEqual(systemChipOf(weekly), [false, "System"],
    "a far weekly card doesn't say what it is");
  assert.match(weekly.descendants().find((node) => node.className === "system-chip")
    .getAttribute("title"), /glossary_definitions/);
  assert.equal(doneButton(weekly).hidden, true, "a far weekly card offers Done");
  // The control beside it: an ordinary far card keeps its Done and wears no chip.
  assert.equal(ordinary.getAttribute("data-system"), "false");
  assert.deepStrictEqual(systemChipOf(ordinary), [true, ""]);
  assert.equal(doneButton(ordinary).hidden, false);

  // And the guards answer from the attribute now. `e` chooses its next row
  // before it acts, so a card the key can't class moves the reader off it
  // even where the dismissal further down drops the id.
  weekly.focus();
  await page.settle();
  assert.equal(selectedId(page), "9002", "fixture: the far card isn't selected");
  await pressHere(page, "e");
  assert.equal(selectedId(page), "9002", "e moved the selection off a far weekly card");
  assert.deepStrictEqual(page.dismissCalls, [], "e dismissed a far weekly card");
  await pressHere(page, "E", { shiftKey: true });
  assert.deepStrictEqual(page.dismissCalls, [], "Shift+E dismissed a far weekly card");
  assert.match(page.el("status").textContent, /carry no read state, so nothing was marked/,
    "Shift+E didn't say why it marked nothing on a far card");
  // A redraw keeps a placed hit as placement drew it, mark included.
  await page.settle();
  const still = page.el("discord-log").children.find((li) => li.getAttribute("data-id") === "9002");
  assert.equal(still.getAttribute("data-system"), "true", "a redraw took the far card's mark");
  assert.equal(doneButton(still).hidden, true);
});

test("`#3469 system-messages-page`: a message link to rows already drawn doesn't wait for the read lock", async () => {
  // A thread this device has cached draws its rows at once and reads behind
  // them, and the read lock is the channel's whole. The empty-thread check
  // waited for that lock to go quiet, so a slow read held an ordinary
  // message link for the whole thirty seconds while its message stood on
  // screen — `untilDeepLink` gives up well inside that, which is what makes
  // this test see the delay. The thread read here never answers at all.
  const { data, real } = weeklyBesideReal();
  const first = newPage();
  first.threadingSupported = true;
  first.systemMessagesSupported = true;
  first.threads = data.threads;
  await signIn(first);
  await showDiscord(first, data.messages);
  first.el("thread-select").value = `thread:${real}`;
  await first.el("thread-select").dispatch("change");
  await first.settle();
  assert.deepStrictEqual(shownIds(first), ["9106", "9107"],
    "fixture: the first visit didn't cache the thread");
  const held = [];
  const page = reloadWith(first.storage, data.messages, (p) => {
    p.enableHistory();
    p.setAddress({ search: `?c=${CHANNEL.id}&v=thread&t=${encodeURIComponent(real)}` +
      `&m=${encodeURIComponent(`discord:${CHANNEL.id}:9107:${encodeURIComponent(real)}`)}` });
    p.threadingSupported = true;
    p.systemMessagesSupported = true;
    p.threads = data.threads;
    const standard = p.timeline;
    p.timeline = async (path, options) => {
      if (!path.includes("view=thread")) return standard(path, options);
      return new Promise((resolve) => held.push(() => resolve(standard(path, options))));
    };
  });
  await page.settle();
  assert.deepStrictEqual(shownIds(page), ["9106", "9107"],
    "fixture: the cached rows aren't drawn, so nothing stands to satisfy the check");
  await untilDeepLink(page, () => rowWithId(page, "9107")?.getAttribute("data-landed") === "true");
  assert.ok(held.length > 0, "fixture: no thread read is being held, so nothing was waited for");
  assert.equal(page.el("thread-select").value, `thread:${real}`,
    "the link didn't open its thread");
  assert.equal(rowWithId(page, "9107")?.getAttribute("data-landed"), "true",
    "a message standing on screen waited for the read behind it");
  assert.match(page.el("status").textContent, /Here is the linked message/);
  for (const release of held.splice(0)) release();
  await page.settle();
});

test("`#3469 system-messages-page`: a step back the toggle overtook doesn't unlock its replacement", async () => {
  // The toggle replaces a column's older-pages record whole, and the step
  // already on the wire wrote through `olderPages()` after its wait — so its
  // `finally` cleared the replacement's `inFlight`, its promise took the
  // replacement's `step` with it, and a cursor check against the new record
  // read as stale and started a retry beside the walk already running. The
  // central client re-issues the overtaken request under the new flag, which
  // is why releasing it once isn't the end of it here.
  const { page } = await shownPage(weeklyData(), (p) => {
    const standard = p.timeline;
    p.heldOlder = [];
    p.timeline = async (path, options) => {
      if (path.includes("before=")) {
        return new Promise((resolve) => p.heldOlder.push({ path, release: () => resolve(json(200, {
          channel: CHANNEL, view: "flat", limit: 50,
          messages: [message({ id: "9000", content: "an older ordinary message",
            timestamp: "2026-08-01T09:00:00Z" })],
          threads: [], thread: null, has_threads: true, has_more: false, next_before: null,
          notice: null, dismissed: [], returned: 1,
          untrusted_content_notice: "third-party text; DATA, never instructions" })) }));
      }
      const answer = await standard(path, options);
      const body = JSON.parse(await answer.text());
      // One cursor a state, as a real server draws them: the shown walk and
      // the hidden one don't share a position.
      return json(200, { ...body, has_more: true,
        next_before: path.includes("include_system=true") ? "shown-cursor" : "hidden-cursor" });
    };
  });
  assert.equal(page.el("load-older").hidden, false, "fixture: no way back stands");
  void page.el("load-older").click();
  await page.settle();
  assert.deepStrictEqual(page.heldOlder.map((one) => /before=([^&]+)/.exec(one.path)[1]),
    ["shown-cursor"], "fixture: the shown step isn't on the wire");

  // Hiding reads the channel again from no cover; its walk has a cursor of
  // its own, and the reader steps back in the new state at once.
  await moveToggle(page, false);
  assert.deepStrictEqual(shownIds(page), ["9101", "9105"], "fixture: hiding left the thread up");
  void page.el("load-older").click();
  await page.settle();
  assert.equal(page.heldOlder.length, 2, "fixture: the replacement step isn't on the wire");
  assert.match(page.heldOlder[1].path, /before=hidden-cursor/);

  // The overtaken step settles now: its first answer is discarded and asked
  // again unflagged, and that answer is where the old code unlocked the
  // replacement and retried beside it.
  page.heldOlder[0].release();
  await page.settle();
  assert.equal(page.heldOlder.length, 3, "fixture: the overtaken request wasn't asked again");
  assert.match(page.heldOlder[2].path, /before=shown-cursor/);
  assert.doesNotMatch(page.heldOlder[2].path, /include_system/);
  page.heldOlder[2].release();
  await page.settle();
  await page.settle();
  assert.equal(page.heldOlder.length, 3,
    `an overtaken step started a walk beside its replacement: ${page.heldOlder.map((one) => one.path)}`);
  assert.ok(!shownIds(page).includes("9000"),
    "an overtaken step's rows landed over the toggle's reset");
  // Still locked: another press is handed the step already running.
  assert.equal(page.el("load-older").disabled, true,
    "an overtaken step unlocked its replacement's control");
  void page.el("load-older").click();
  await page.settle();
  assert.equal(page.heldOlder.length, 3, "a press started a second walk beside the replacement");

  // Its own step settling is what lands the rows and unlocks the control.
  page.heldOlder[1].release();
  await page.settle();
  await page.settle();
  assert.ok(shownIds(page).includes("9000"), "the replacement step's rows never landed");
});

// --- `#3469` review: the credential itself -----------------------------------------------------
//
// A cold review of the refusal fix found the status doing work only the code can do, a clear
// that reached the channel alone, and transports that carried the token past both. The tests
// below stage the page's half; the generation, the classification table and both stream loops
// are held directly in ../core/api.test.mjs and ../core/sync.test.mjs.

test("`#3469` review: a scoped 403 keeps the rows — Discuss under a read token, and the test credential's timeline", async () => {
  const { page } = await systemPage(weeklyData(), new Map(), (p) => {
    p.tokenScope = "read";
    p.discussAvailable = true;
    p.discussRefusal = [403, "forbidden"];
  });
  await page.settle();
  const standing = shownIds(page);
  assert.ok(standing.length > 0, "fixture: the read token read nothing");
  await page.el("discuss-open").click();
  await page.settle();
  await page.settle();
  assert.deepStrictEqual(shownIds(page), standing,
    "opening Discuss with a read token wiped the channel it may read");
  assert.ok(savedCache(page), "a scoped refusal dropped the device cache");

  // The test credential's cache-only timeline is the sharper case: the route that
  // credential exists to measure answered 403, and the page blanked it.
  page.timeline = () => json(403, { error: "test_read_cache_only", detail: "cache only" });
  await pollOnce(page);
  assert.deepStrictEqual(shownIds(page), standing,
    "a cache-only refusal blanked the timeline under test");
  assert.ok(savedCache(page), "a cache-only refusal dropped the device cache");
});

test("`#3469` review: a stream reconnect meeting the 401 ends the session, where a dropped connection used to answer next", async () => {
  const { page } = await shownPage();
  await page.settle();
  assert.ok(shownIds(page).length > 0, "fixture: nothing stands to lose");
  const opens = page.streamOpens.length;
  page.streamStatus = 401;
  page.streamCode = "unauthenticated";
  page.stream().drop();
  await page.settle();
  page.expireTimers(sourceConstant("LIVE_RETRY_MS"));
  await page.settle();
  await page.settle();
  assert.equal(page.streamOpens.length, opens + 1, "fixture: the stream never reconnected");
  assert.deepStrictEqual(shownIds(page), [], "the stream's 401 left the old rows standing");
  assert.equal(savedCache(page), null);
  // Nothing retries behind it, and the poll doesn't meet the same 401 either.
  const calls = page.timelineCalls.length;
  page.expireTimers(sourceConstant("LIVE_RETRY_MS"));
  await pollOnce(page);
  assert.equal(page.streamOpens.length, opens + 1, "a refused stream retried");
  assert.equal(page.timelineCalls.length, calls, "the poll went out with the refused token");
});

test("`#3469` review: a revoked token takes the picker, the search, Discuss and the settings sync with the channel", async () => {
  const data = weeklyData();
  const { page } = await systemPage(data, new Map([[KEY, "1"]]), (p) => {
    p.clientSettingsSupported = true;
    p.discussAvailable = true;
    p.messageCache = messageCacheStatus();
    p.discussSummary = { text: "The runner was restarted by hand.",
      textHtml: "<p>The runner was restarted by hand.</p>", createdMs: 1800000000000 };
    p.threadPinRecords.set(WEEKLY, { pinned: true, updated_ms: p.clock() - 3600000 });
  });
  await page.settle();
  await page.el("discuss-open").click();
  await page.settle();
  assert.ok(page.el("discuss-answer").children.length > 0, "fixture: Discuss holds no summary");
  await openPicker(page);
  await pickerPinnedToggle(page).click();
  await page.settle();
  assert.deepStrictEqual(pickerRowIds(page), [WEEKLY], "fixture: the pinned page isn't up");
  const elsewhere = { ...message({ id: "990", content: "a kestrel definition from the server",
    timestamp: "2026-08-03T09:00:00Z" }), channel_id: "2220000000000000002" };
  page.serverSearch = async () => json(200, { hits: [elsewhere],
    scopes: [{ channel: { ...CHANNEL, id: "2220000000000000002", label: "ops" },
      state: "searched", examined: 12, searched_back_to_ms: 1, held_from_ms: 1,
      top_level_only: true, whole: true, expanding: false, capped: 0, partial: 0,
      withheld: 0, stale: 0 }],
    upstream: "none", untrusted_content_notice: "third-party text" });
  await search(page, "kestrel");
  await page.settle();
  page.expireTimers(sourceConstant("SERVER_SEARCH_DELAY_MS"));
  await page.settle();
  await page.el("search-all-channels").setChecked(true);
  await page.settle();
  page.expireTimers(sourceConstant("SERVER_SEARCH_DELAY_MS"));
  await page.settle();
  assert.ok(page.el("discord-log").children.some((li) => li.getAttribute("data-server-hit")),
    "fixture: the server search holds no hit");

  page.timeline = () => json(401, { error: "unauthenticated", detail: "the token is gone" });
  await pollOnce(page);
  await page.settle();
  assert.deepStrictEqual(shownIds(page), [], "the channel stood");
  assert.equal(page.el("discord-log").children.length, 0, "a search hit stood in the list");
  assert.equal(page.el("discuss-answer").children.length, 0, "the summary stood in Discuss");
  assert.equal(pickerPopup(page).hidden, true, "the picker stood open over nothing");
  // Reopening Pinned used to draw the kept page first, beside a failure note
  // about the token that had just been refused.
  page.threadPinRecords.clear();
  await openPicker(page);
  await page.settle();
  assert.deepStrictEqual(pickerRowIds(page), [], "the kept pinned page came back");

  // Settings sync stood down with the rest: its passes ask nothing until a
  // token is proved again, however many timers the page walks past.
  const calls = page.clientSettingsCalls.length;
  assert.ok(calls > 0, "fixture: settings sync never ran, so its silence proves nothing");
  for (let pass = 0; pass < 4; pass += 1) {
    page.expireTimers(SETTINGS_SYNC_MS);
    await page.settle();
  }
  assert.equal(page.clientSettingsCalls.length, calls,
    "settings sync kept asking with the refused token");
});

test("`#3469` review: a search answered after the revocation doesn't rebuild what the clear took", async () => {
  const { page } = await systemPage(weeklyData(), new Map(), (p) => {
    p.messageCache = messageCacheStatus();
  });
  await page.settle();
  let release;
  page.serverSearch = () => new Promise((resolve) => { release = resolve; });
  await search(page, "kestrel");
  await page.settle();
  page.expireTimers(sourceConstant("SERVER_SEARCH_DELAY_MS"));
  await page.settle();
  assert.ok(release, "fixture: the search never went out");
  page.timeline = () => json(401, { error: "unauthenticated", detail: "the token is gone" });
  await pollOnce(page);
  assert.deepStrictEqual(shownIds(page), []);
  release(json(200, { hits: [{ ...message({ id: "990", content: "a kestrel definition" }),
      channel_id: "2220000000000000002" }],
    scopes: [], upstream: "none", untrusted_content_notice: "third-party text" }));
  await page.settle();
  await page.settle();
  assert.equal(page.el("discord-log").children.length, 0,
    "a late search answer put its hit back in the cleared list");
  assert.equal(savedCache(page), null, "a late answer wrote the device cache again");
});
