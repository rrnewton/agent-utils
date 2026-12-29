// The app page's tests: reading messages aloud: blocks, sentences, pieces, the pace, tickets and recovery.
//
// One feature's file of the suite tests/js/voice_page.test.mjs runs, against the fixture in
// ./fixture.mjs. Run with the rest of the suite, or alone: node --test tests/js/page/read-aloud.mjs.

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";

import { WEB } from "../../../web/page_sources.mjs";

import { cycleView, BASE_CSS, BOTTOM_SLACK_PX, CHANNEL, CODER, COLLAPSE_OVER_CHARS, CSS_CODE, DESKTOP_QUERY,
  DISCORD_POLL_MS, HTML_CODE, MODULE_CODE, NOISE_MATCHING, OTHER_CHANNEL, OWN, OWN_READ_APPLY_ARM_MS, PAGE_ELEMENTS, PULL_ARM_PX,
  RUN_THREAD, SCRIPT, SCRIPT_CODE, SPEECH_PIECES, assertMarkupContains, atBottomOf, bookmarkAt,
  PAGE_CODE, brokenModule, brokenScript, channelRow, cssBlock, cssBlockIn, cssBlockOutside, cssRules,
  delayedReply, deliver, forwardTimeline, pollOnce, doneButton, errorResponse, focusOn, foldButton, helpEntry, hold,
  inReadingMode, joined, json, keyboardPageAtTop, longMessage, mainOnlyThreadPage, markupPlace,
  message, newPage, openReplyOn, optionText, outgoingRetry, outgoingRows, outgoingSpinner,
  parkMidway, parseSanitizedHtml, passTime, pcm, pickThread, press, pressHere, pullDown, reReadChannel, readAloudMessages,
  readButton, relayed, reloadWith, reopenedChannel, replyArrowOf, replyButton, replyInStream, row,
  rowState, rowWithId, runId, runThread, savedOutgoing, selectedId, sentWithoutKey, setReadNew,
  settingsGroup, showDiscord, shownIds, signIn, sourceConstant, speakRelay, splitPost, sseMessage,
  startTalking, takesASide, tallChannel, test, threadBadge, threadButton, threadData, threadOptions,
  threadPage, timelineAnswer, turnSummariesOn, turnTodoOn, unreadChip, viewOf, wavHeader, whoOf,
  withLiveChannel, chooseMode, chooseReadMode, enterChannel, enterDocs, enterVoice,
  readChannel, serveByChannel, untilDeepLink, TOKEN_STORAGE_KEY, storageChanged, recoverCredential} from "./fixture.mjs";

// Device speech is selected by the backend; cloud audio remains covered by the existing tests.
const DEVICE_SPEECH = { backend: "browser", label: "Device voice", playback: "browser", local_only: true, pacing: { min: 50, max: 200, step: 1, own_max: 200 } };

function devicePage(voices, store = new Map()) {
  const page = newPage(store);
  page.readAloud = DEVICE_SPEECH;
  page.enableDeviceSpeech(voices);
  return page;
}

test("device speech reads the full raw combined row synchronously without a speech HTTP request", async () => {
  const page = devicePage();
  await signIn(page);
  const text = "The complete message. " + "Another sentence with enough detail to span several utterances. ".repeat(12);
  const messages = [
    message({ id: "1000000000000000001", content: text, timestamp: "2026-08-19T14:00:00Z" }),
    message({ id: "1000000000000000002", content: "The final part of the same row.", timestamp: "2026-08-19T14:00:01Z" }),
  ];
  const rows = await inReadingMode(page, messages);
  assert.equal(rows.length, 1, "fixture did not produce the combined row");
  const tapped = rows[0].dispatch("click", {});
  assert.equal(page.deviceSpeech.utterances.length, 1, "speak was deferred beyond the tap's call stack");
  await tapped;
  assert.equal(rowState(page, 0).reading, "true");
  assert.deepEqual(page.dismissCalls, []);
  const spoken = [];
  for (let at = 0; at < page.deviceSpeech.utterances.length; at += 1) {
    const utterance = page.deviceSpeech.utterances[at];
    spoken.push(utterance.text);
    assert.ok(Array.from(utterance.text).length <= 180, "an utterance exceeds mobile-safe chunk size");
    assert.equal(utterance.voice.localService, true);
    assert.equal(utterance.lang, "en-US");
    if (at + 1 < 3) assert.deepEqual(page.dismissCalls, [], "archived before all chunks finished");
    utterance.end();
  }
  await page.settle();
  assert.equal(spoken.join(" "), messages.map((m) => m.content).join(" ").replace(/\s+/g, " ").trim());
  assert.deepEqual(page.dismissCalls, [{ messages: messages.map((m) => m.id) }]);
  assert.deepEqual(page.prepareCalls, []);
  assert.deepEqual(page.speakCalls, []);
  assert.equal(page.players.length, 0);
});

test("tapping Read with no error showing leaves a reader near the newest line where they are", async () => {
  // `#33 error-banner-scroll-shift`. Reading clears the error panel on its way in whether or not
  // one is up. Holding the reader for a panel that is not there snapped anyone within
  // BOTTOM_SLACK_PX of the newest line down onto it, under the thumb that had just tapped a row.
  const readNearTheBottom = async (script) => {
    const page = newPage(new Map(), script);
    page.readAloud = DEVICE_SPEECH;
    page.enableDeviceSpeech();
    await signIn(page);
    const messages = Array.from({ length: 8 }, (_, i) => message({
      id: `10000000000000001${String(i).padStart(2, "0")}`,
      author: i % 2 ? "ci-bot" : "deploy-bot",
      author_id: i % 2 ? "1000000000000000001" : "1000000000000000002",
      content: longMessage(`m${i}`),
    }));
    const rows = await inReadingMode(page, messages);
    const area = page.el("scroll-area");
    assert.ok(area.scrollHeight > area.clientHeight * 2, "the fixture cannot scroll, so this proves nothing");
    area.scrollTop = area.scrollHeight - area.clientHeight - Math.floor(BOTTOM_SLACK_PX / 2);
    const before = area.scrollTop;
    assert.ok(atBottomOf(area) && before < area.scrollHeight - area.clientHeight,
      "the reader is not inside the slack short of the newest line, so this is not the case here");
    assert.equal(page.el("error-wrap").hidden, true, "an error is showing, so this is not the case here");
    await rows.at(-2).dispatch("click", {});
    await page.settle();
    assert.equal(page.deviceSpeech.utterances.length > 0, true, "the tap did not start reading");
    return area.scrollTop - before;
  };
  const held = await readNearTheBottom(SCRIPT);
  assert.equal(held, 0, `tapping Read moved the reader by ${held}px`);
  const moved = await readNearTheBottom(await brokenModule([{ file: "src/view/shell/notices.ts", find: "    if (box.hidden) return;\n", replace: "" }]));
  assert.ok(moved > 0, "the negative control did not snap the reader, so the check above proves nothing");
});

test("`#2351 vibe-talk-read-strip-foot-reader-moves`: the read strip coming and going never moves a reader at the newest line", async () => {
  // Owner 370 (R12). On a phone the strip playing is a row of its own over the dock and the list ends
  // at its top, so the list's frame loses the strip's height as a read starts and gets it back as it
  // stops. The strip's measure took a reader at the foot down to the new foot: the message being read
  // went up by the strip's height (47 px at 393x852) and came back as the strip went.
  const STRIP_PX = 47;
  const readAtTheFoot = async (script) => {
    // Sizes watched, so the keepers note that the reader follows the foot (`#1185`).
    const page = newPage(new Map(), script, (p) => p.enableResizeObserver());
    page.readAloud = DEVICE_SPEECH;
    page.enableDeviceSpeech();
    await signIn(page);
    // Short messages: a long one opens as it is read, which is growth of its own, not the strip's.
    const messages = Array.from({ length: 30 }, (_, i) => message({
      id: `10000000000000002${String(i).padStart(2, "0")}`,
      author: i % 2 ? "ci-bot" : "deploy-bot",
      author_id: i % 2 ? "1000000000000000001" : "1000000000000000002",
      content: `strip ${i}: the build finished and the deploy is waiting for a look.`,
    }));
    const rows = await inReadingMode(page, messages);
    const area = page.el("scroll-area");
    assert.ok(area.scrollHeight > area.clientHeight * 2, "the fixture cannot scroll, so this proves nothing");
    // The list's first size report takes the keeper's note of where the reader stands (`#1185`);
    // their scroll to the foot then notes them following it.
    page.resized(page.el("pane-discord"));
    area.scrollTop = area.scrollHeight - area.clientHeight;
    await area.dispatch("scroll", {});
    await page.settle();
    const before = area.scrollTop;
    const frame = area.clientHeight;
    const strip = page.el("read-steer");
    assert.equal(strip.hidden, true, "the strip is already up, so this is not the case here");
    // The phone's layout with the strip up: the strip measures its height and the list's frame is
    // that much shorter, a frame change with no scroll event.
    strip.offsetHeight = STRIP_PX;
    area.clientHeight = frame - STRIP_PX;
    await rows.at(-1).dispatch("click", {});
    await page.settle();
    // The browser's next rendering: the list reports its new size, and the strip its own.
    page.resized(area);
    page.resized(strip);
    await page.settle();
    assert.equal(page.deviceSpeech.utterances.length > 0, true, "the tap did not start reading");
    assert.equal(strip.hidden, false, "the read did not bring up the strip, so this is not the case here");
    const shown = area.scrollTop - before;
    // ...and with it gone: the strip measures nothing and the frame is whole again.
    strip.offsetHeight = 0;
    area.clientHeight = frame;
    await rows.at(-1).dispatch("click", {});
    await page.settle();
    page.resized(area);
    page.resized(strip);
    await page.settle();
    assert.equal(strip.hidden, true, "tapping the row being read did not stop it, so this is not the case here");
    return { shown, gone: area.scrollTop - before };
  };
  const held = await readAtTheFoot(SCRIPT);
  assert.deepEqual(held, { shown: 0, gone: 0 }, `the strip moved the reader: ${JSON.stringify(held)}`);
  const moved = await readAtTheFoot(await brokenModule([{ file: "src/app/main.js",
    find: "  const pinned = !landed && !holdsReader && screens.screen()", replace: "  const pinned = !landed && screens.screen()" }]));
  assert.ok(moved.shown > 0, `the negative control did not take the reader to the foot (${JSON.stringify(moved)}), so the check above proves nothing`);
});

test("`#2367 vibe-talk-read-row-moves-start-stop`: a read stopping holds the row being read where the frame growing back would clamp it", async () => {
  // Rule 370. While a read plays on a phone the list ends at the strip's top; a reader taken to that
  // shorter list's end (the read's follow) is further down than the list overflows once the strip
  // goes, and the browser's clamp dropped every row by the strip's height as the read stopped.
  const STRIP_PX = 47;
  const stopFromTheFoot = async (script) => {
    const page = newPage(new Map(), script, (p) => p.enableResizeObserver());
    page.readAloud = DEVICE_SPEECH;
    page.enableDeviceSpeech();
    await signIn(page);
    const messages = Array.from({ length: 30 }, (_, i) => message({
      id: `10000000000000003${String(i).padStart(2, "0")}`,
      author: i % 2 ? "ci-bot" : "deploy-bot",
      author_id: i % 2 ? "1000000000000000001" : "1000000000000000002",
      content: `stop ${i}: the build finished and the deploy is waiting for a look.`,
    }));
    const rows = await inReadingMode(page, messages);
    const area = page.el("scroll-area");
    const frame = area.clientHeight;
    // The phone's layout as the browser lays it out: the list ends at the strip's top, its frame
    // short by the height the strip's measure writes, and a position past the new end clamped.
    const write = area.style.setProperty;
    area.style.setProperty = (name, value) => {
      write(name, value);
      if (name !== "--read-steer-height") return;
      area.clientHeight = frame - (parseFloat(value) || 0);
      area.scrollTop = area.scrollTop;
    };
    // ...and the room a hold keeps, which the fixture otherwise lays out as nothing: the pane's
    // least height (the floor) and the list's padding past its last row.
    const pane = page.el("pane-discord");
    const paneHeight = pane.height.bind(pane);
    pane.height = () => Math.max(paneHeight(), parseFloat(pane.style.minHeight) || 0);
    const list = page.el("discord-log");
    const listHeight = list.height.bind(list);
    list.height = () => listHeight() + (parseFloat(list.style.paddingBottom) || 0);
    // The scroller answers whether it holds a node, as a browser's does (the room's owner asks it).
    area.contains = (node) => {
      for (let at = node; at; at = at.parentNode) if (at === area) return true;
      return false;
    };
    page.resized(page.el("pane-discord"));
    area.scrollTop = area.scrollHeight - area.clientHeight;
    await area.dispatch("scroll", {});
    await page.settle();
    const strip = page.el("read-steer");
    strip.offsetHeight = STRIP_PX;
    await rows.at(-1).dispatch("click", {});
    await page.settle();
    assert.equal(strip.hidden, false, "the read did not bring up the strip, so this is not the case here");
    assert.equal(area.clientHeight, frame - STRIP_PX, "the model did not shorten the frame, so this is not the case here");
    // The read's follow takes the reader to the shorter list's end, as it does on a phone, and the
    // list reports the size it plays at.
    area.scrollTop = area.scrollHeight - area.clientHeight;
    await area.dispatch("scroll", {});
    await page.settle();
    const dock = page.el("dock");
    dock.offsetHeight = 50;
    page.resized(area);
    await page.settle();
    const row = rows.at(-2);
    const before = row.getBoundingClientRect().top;
    strip.offsetHeight = 0;
    await rows.at(-1).dispatch("click", {});
    await page.settle();
    assert.equal(strip.hidden, true, "tapping the row being read did not stop it, so this is not the case here");
    assert.equal(area.clientHeight, frame, "the model did not give the frame back, so this is not the case here");
    // The browser's next rendering: the bar's second row and the chips come back as the read's
    // layout goes, and the list, the chips row and the strip report their sizes. Taking the reader to
    // the foot at either report reclaimed the held room.
    dock.offsetHeight += 42;
    page.resized(area);
    page.resized(page.el("scroll-tools"));
    page.resized(strip);
    await page.settle();
    return row.getBoundingClientRect().top - before;
  };
  const held = await stopFromTheFoot(SCRIPT);
  assert.equal(held, 0, `the read stopping moved the row being read by ${held}px`);
  const dropped = await stopFromTheFoot(await brokenModule([{ file: "src/app/main.js",
    find: "    if (held && held.parentNode) scrollKeeping.holdRowAt(", replace: "    if (false) scrollKeeping.holdRowAt(" }]));
  assert.ok(dropped > 0, `the negative control did not drop the row (${dropped}px), so the check above proves nothing`);
  // The hold alone is not enough: the chips row's report at the next rendering found the reader at
  // the foot of the held room and took them to it, and the room went with it.
  const reclaimed = await stopFromTheFoot(await brokenModule([{ file: "src/view/channel/footroom.ts",
    find: "    if (deps.holdsRoom && deps.holdsRoom(area)) return false;\n", replace: "" }]));
  assert.ok(reclaimed > 0, `the room's negative control did not drop the row (${reclaimed}px), so the veto is unproven`);
  const docked = await stopFromTheFoot(await brokenModule([{ file: "src/view/channel/listkeepers.ts",
    find: "      if (deps.holdsRoom && deps.holdsRoom(area)) return;\n", replace: "" }]));
  assert.ok(docked > 0, `the dock's negative control did not drop the row (${docked}px), so its veto is unproven`);
});

test("device speech ignores remote voices and waits for a fresh tap when installed voices appear", async () => {
  const remote = { name: "Cloud voice", lang: "en-US", localService: false, default: true };
  const page = devicePage([remote]);
  await signIn(page);
  const rows = await inReadingMode(page, [message({ content: "Hello from the phone" })]);
  await rows[0].dispatch("click", {});
  await page.settle();
  assert.equal(page.deviceSpeech.utterances.length, 0);
  assert.match(page.el("error").textContent, /Text-to-speech.*download a voice/);
  assert.equal(readButton(page).getAttribute("data-read-state"), "failed");
  const local = { name: "Downloaded English", lang: "en-US", localService: true, default: false };
  page.deviceSpeech.setVoices([remote, local]);
  assert.equal(page.deviceSpeech.utterances.length, 0, "voiceschanged tried to speak without a new user gesture");
  assert.equal(readButton(page).getAttribute("data-read-state"), "ready");
  assert.match(page.el("status").textContent, /Tap a message/);
  await rows[0].dispatch("click", {});
  assert.equal(page.deviceSpeech.utterances[0].voice, local);
  assert.deepEqual(page.prepareCalls, []);
  assert.deepEqual(page.speakCalls, []);
});

test("device speech gives useful unsupported-browser guidance without falling back to cloud audio", async () => {
  const page = newPage();
  page.readAloud = DEVICE_SPEECH;
  await signIn(page);
  const rows = await showDiscord(page, [message()]);
  await readButton(page).click();
  await page.settle();
  assert.match(page.el("error").textContent, /Chrome on Android/, "Read looked inert until a row tap");
  assert.equal(readButton(page).getAttribute("data-read-state"), "failed");
  await rows[0].dispatch("click", {});
  await page.settle();
  assert.match(page.el("error").textContent, /Chrome on Android/);
  assert.equal(readButton(page).getAttribute("data-read-state"), "failed");
  assert.deepEqual(page.prepareCalls, []);
  assert.deepEqual(page.speakCalls, []);
  assert.deepEqual(page.dismissCalls, []);
});

test("device speech picks the device language and applies pace to every subsequent chunk", async () => {
  const french = { name: "French", lang: "fr-FR", localService: true, default: true };
  const english = { name: "English", lang: "en-US", localService: true, default: false };
  const page = devicePage([french, english]);
  await signIn(page);
  const rows = await inReadingMode(page, [message({ content: "A sentence long enough to make multiple parts. ".repeat(12) })]);
  assert.match(page.el("speed-value").textContent, /device default/);
  page.el("read-speed-box").value = "145";
  await page.el("read-speed-box").dispatch("change");
  await rows[0].dispatch("click", {});
  assert.equal(page.deviceSpeech.utterances[0].voice, english);
  assert.equal(page.deviceSpeech.utterances[0].rate, 1.45);
  page.el("read-speed-box").value = "180%";
  await page.el("read-speed-box").dispatch("change");
  page.deviceSpeech.utterances[0].end();
  assert.equal(page.deviceSpeech.utterances[1].rate, 1.8);
  assert.deepEqual(page.prepareCalls, []);
});

test("device speech refuses a default local voice in the wrong language", async () => {
  const french = { name: "French default", lang: "fr-FR", localService: true, default: true };
  const page = devicePage([french]);
  await signIn(page);
  const rows = await inReadingMode(page, [message({ content: "This sentence must stay English." })]);
  await rows[0].dispatch("click", {});
  await page.settle();
  assert.equal(page.deviceSpeech.utterances.length, 0);
  assert.match(page.el("error").textContent, /matches this browser's language/);
  assert.equal(readButton(page).getAttribute("data-read-state"), "failed");
});

test("device speech accepts a local voice from another region of the same language", async () => {
  const french = { name: "French default", lang: "fr-FR", localService: true, default: true };
  const british = { name: "British English", lang: "en_GB", localService: true, default: false };
  const page = devicePage([french, british]);
  await signIn(page);
  const rows = await inReadingMode(page, [message({ content: "This sentence stays English." })]);
  await rows[0].dispatch("click", {});
  assert.equal(page.deviceSpeech.utterances.length, 1);
  assert.equal(page.deviceSpeech.utterances[0].voice, british);
  assert.equal(page.deviceSpeech.utterances[0].lang, "en_GB");
});

test("device speech prefers the configured default among same-language local voices", async () => {
  const first = { name: "First English", lang: "en-US", localService: true, default: false };
  const configured = { name: "Configured English", lang: "en-US", localService: true, default: true };
  const page = devicePage([first, configured]);
  await signIn(page);
  const rows = await inReadingMode(page, [message({ content: "Use the configured device voice." })]);
  await rows[0].dispatch("click", {});
  assert.equal(page.deviceSpeech.utterances[0].voice, configured);
});

test("device speech ignores late callbacks from a chunk that has already finished", async () => {
  const page = devicePage();
  await signIn(page);
  const rows = await inReadingMode(page, [message({ content: "A sentence with several more parts to follow. ".repeat(10) })]);
  await rows[0].dispatch("click", {});
  const first = page.deviceSpeech.utterances[0];
  first.end();
  assert.equal(page.deviceSpeech.utterances.length, 2);
  first.end();
  first.fail();
  assert.equal(page.deviceSpeech.utterances.length, 2, "a completed chunk queued its successor twice");
  assert.equal(page.deviceSpeech.cancellations, 0, "an old chunk canceled the next chunk");
  assert.equal(rowState(page, 0).reading, "true");
  assert.deepEqual(page.dismissCalls, []);
});

test("device speech keeps Unicode intact across a long unbroken message", async () => {
  const page = devicePage();
  await signIn(page);
  const content = "🎵".repeat(410);
  const rows = await inReadingMode(page, [message({ content })]);
  await rows[0].dispatch("click", {});
  for (let at = 0; at < page.deviceSpeech.utterances.length; at += 1) {
    assert.doesNotMatch(page.deviceSpeech.utterances[at].text, /[\uD800-\uDBFF](?![\uDC00-\uDFFF])|(?<![\uD800-\uDBFF])[\uDC00-\uDFFF]/u);
    page.deviceSpeech.utterances[at].end();
  }
  await page.settle();
  assert.equal(page.deviceSpeech.utterances.map((part) => part.text).join(""), content);
  assert.equal(page.dismissCalls.length, 1);
});

test("device speech reads the server-prepared body, including UID and diff names", async () => {
  const page = devicePage();
  await signIn(page);
  const messages = [message({
    content: "Review D1234567890 for 1000000000000000789",
    spoken_content: "Review Diff ending in 890 for UID ending in 789",
  })];
  const rows = await inReadingMode(page, messages);
  await rows[0].dispatch("click", {});

  assert.equal(page.deviceSpeech.utterances[0].text, messages[0].spoken_content);
  assert.doesNotMatch(page.deviceSpeech.utterances[0].text, /D1234567890|1000000000000000789/);
  assert.deepEqual(page.prepareCalls, [], "device speech made a network preparation request");
});

// With empty messages shown (`#386 hide-empty-messages`): hidden, the default, there is no row to tap.
for (const content of ["", "   "]) {
  test(`device speech does not archive a message with ${JSON.stringify(content)} text`, async () => {
    const page = devicePage(undefined, new Map([["vibe-talk.voice.hide-empty", "0"]]));
    await signIn(page);
    const rows = await inReadingMode(page, [message({ content })]);
    await rows[0].dispatch("click", {});
    await page.settle();
    assert.match(page.el("error").textContent, /no text to read/);
    assert.equal(page.deviceSpeech.utterances.length, 0);
    assert.deepEqual(page.dismissCalls, []);
  });
}

test("device speech cancellation, replacement, and stale events cannot archive an unread row", async () => {
  const page = devicePage();
  await signIn(page);
  const rows = await inReadingMode(page, [
    message({ id: "1000000000000000001", content: "first" }),
    message({ id: "1000000000000000002", content: "second" }),
  ]);
  await rows[0].dispatch("click", {});
  const first = page.deviceSpeech.utterances[0];
  await rows[1].dispatch("click", {});
  assert.equal(page.deviceSpeech.cancellations, 1);
  first.end();
  first.fail();
  assert.equal(rowState(page, 1).reading, "true");
  assert.deepEqual(page.dismissCalls, []);
  await rows[1].dispatch("click", {});
  page.deviceSpeech.utterances[1].end();
  assert.equal(page.deviceSpeech.cancellations, 2);
  assert.equal(page.deviceSpeech.utterances.length, 2, "second tap restarted rather than stopped");
  assert.deepEqual(page.dismissCalls, []);
  assert.equal(rowState(page, 1).reading, "false");
});

test("device speech is interruptible while the engine has not started speaking", async () => {
  const page = devicePage();
  page.deviceSpeech.autoStart = false;
  await signIn(page);
  const rows = await inReadingMode(page, [message()]);
  await rows[0].dispatch("click", {});
  assert.equal(readButton(page).getAttribute("data-read-state"), "working");
  await rows[0].dispatch("click", {});
  page.deviceSpeech.utterances[0].start();
  page.deviceSpeech.utterances[0].end();
  assert.equal(page.deviceSpeech.cancellations, 1);
  assert.deepEqual(page.dismissCalls, []);
  assert.equal(rowState(page, 0).reading, "false");
  assert.equal(readButton(page).getAttribute("data-read-state"), "ready");
});

for (const action of ["stop", "view", "settings"]) {
  test(`device speech cancels when leaving playback by ${action}`, async () => {
    const page = devicePage();
    await signIn(page);
    const rows = await inReadingMode(page, [message()]);
    await rows[0].dispatch("click", {});
    // Stop, beside Read: Read itself is the read's Pause while it plays (`#434 read-aloud-pause`).
    if (action === "stop") await page.el("read-aloud-stop").click();
    if (action === "view") await cycleView(page);
    if (action === "settings") await page.el("open-settings").click();
    page.deviceSpeech.utterances[0].end();
    assert.equal(page.deviceSpeech.cancellations, 1);
    assert.deepEqual(page.dismissCalls, []);
    assert.equal(rowState(page, 0).reading, "false");
  });
}

for (const error of ["not-allowed", "voice-unavailable", "audio-hardware", "network"]) {
  test(`device speech surfaces ${error} without archiving or starting a cloud request`, async () => {
    const page = devicePage();
    await signIn(page);
    const rows = await inReadingMode(page, [message()]);
    await rows[0].dispatch("click", {});
    page.deviceSpeech.utterances[0].fail(error);
    await page.settle();
    assert.equal(page.el("error").hidden, false);
    assert.equal(readButton(page).getAttribute("data-read-state"), "failed");
    assert.deepEqual(page.dismissCalls, []);
    assert.deepEqual(page.speakCalls, []);
    assert.equal(rowState(page, 0).reading, "false");
  });
}

for (const started of [false, true]) {
  test(`device speech watchdog cancels an engine that never ${started ? "finishes" : "starts"}`, async () => {
    const page = devicePage();
    page.deviceSpeech.autoStart = started;
    await signIn(page);
    const rows = await inReadingMode(page, [message()]);
    await rows[0].dispatch("click", {});
    const timerDelay = sourceConstant(started ? "BROWSER_SPEECH_FINISH_MS" : "BROWSER_SPEECH_START_MS");
    assert.ok(page.expireTimers(timerDelay) >= 1);
    assert.match(page.el("error").textContent, /stopped responding/);
    assert.equal(readButton(page).getAttribute("data-read-state"), "failed");
    assert.equal(page.deviceSpeech.cancellations, 1);
    page.deviceSpeech.utterances[0].start();
    page.deviceSpeech.utterances[0].end();
    assert.deepEqual(page.dismissCalls, []);
    assert.equal(rowState(page, 0).reading, "false");
  });
}

test("device speech clears watchdogs on stop and replaces the failed status on a successful retry", async () => {
  const page = devicePage();
  await signIn(page);
  const rows = await inReadingMode(page, [message()]);
  // `#1781`: landing on the Channel at sign-in arms a minute timer of the channel's own at
  // the finish watchdog's delay; the watchdog is counted against it below.
  const finishMs = sourceConstant("BROWSER_SPEECH_FINISH_MS");
  const strayFinish = [...page.timers.values()].filter((timer) => timer.ms === finishMs).length;
  await rows[0].dispatch("click", {});
  page.deviceSpeech.utterances[0].fail("not-allowed");
  assert.match(page.el("status").textContent, /was blocked/);
  await rows[0].dispatch("click", {});
  assert.equal(page.el("error").hidden, true);
  assert.match(page.el("status").textContent, /Reading with Device voice/);
  await readButton(page).click();
  assert.equal(page.expireTimers(sourceConstant("BROWSER_SPEECH_START_MS")), 0);
  assert.equal(page.expireTimers(finishMs), strayFinish, "the finish watchdog outlived the stop");
  assert.equal(page.el("error").hidden, true);
  assert.deepEqual(page.dismissCalls, []);
});

test("device speech cannot overlap a live voice call or be recorded by its microphone", async () => {
  const page = devicePage();
  await startTalking(page);
  const rows = await inReadingMode(page, [message()]);
  await rows[0].dispatch("click", {});
  await page.settle();
  assert.match(page.el("error").textContent, /Hang up the voice call/);
  assert.equal(page.deviceSpeech.utterances.length, 0);
  assert.equal(page.sockets[0].readyState, 1, "reading closed the live call");
  assert.ok(page.tracks.every((track) => track.stops === 0), "reading stopped microphone capture");
  assert.deepEqual(page.speakCalls, []);
});

test("a configured audio speech backend keeps using server audio even when device voices exist", async () => {
  const page = devicePage();
  page.readAloud = { backend: "elevenlabs", label: "ElevenLabs", playback: "audio", local_only: false, pacing: { min: 50, max: 200, step: 1, own_max: 200 } };
  await signIn(page);
  const rows = await inReadingMode(page, [message()]);
  await rows[0].dispatch("click", {});
  await page.settle();
  assert.ok(page.prepareCalls.length > 0);
  assert.equal(page.players.length, 1);
  assert.equal(page.deviceSpeech.utterances.length, 0);
});

test("the channel bar switches between configured agent audio and device audio locally", async () => {
  // Visibility is read from the `hidden` ATTRIBUTE: the icons are <svg>, where `.hidden` is an
  // expando a browser ignores. Reading the property back passed while a phone showed the phone
  // icon in both modes.
  const shown = (id) => !page.el(id).hasAttribute("hidden");
  const page = devicePage();
  // A label no vendor ships: the agent side is named only by the configured provider profile.
  page.readAloud = { backend: "conversation", label: "Internal voice preview", playback: "audio", local_only: false, pacing: { min: 50, max: 200, step: 1, own_max: 200 } };
  await signIn(page);
  const rows = await showDiscord(page, [message({ content: "read this locally" })]);
  const toggle = page.el("audio-source");
  assert.equal(toggle.hidden, false);
  assert.equal(toggle.getAttribute("aria-checked"), "true");
  assert.equal(toggle.getAttribute("aria-label"), "Read messages with Internal voice preview");
  assert.equal(toggle.title, "Internal voice preview. Tap to use device audio.");
  assert.equal(page.el("settings-audio-source").value, "agent");
  assert.equal(page.el("settings-agent-audio").hasAttribute("hidden"), false);
  assert.equal(shown("audio-device-icon"), false, "agent audio still shows the phone icon");
  assert.equal(shown("audio-agent-icon"), true, "agent audio does not show its cloud icon");
  assert.match(HTML_CODE, /id="audio-device-icon"[^>]*data-icon="device"/);
  assert.match(HTML_CODE, /id="audio-agent-icon"[^>]*data-icon="cloud"/);
  for (const [where, code] of [["web/voice.js", SCRIPT_CODE], ["web/src/", MODULE_CODE], ["web/voice.html", HTML_CODE]]) {
    // #683 elevenlabs-credits names the vendor and its billing page in
    // two quota notices. The ordinary controls still use the profile label.
    const ordinary = code
      .replace("the ElevenLabs account is out of credits; add more at elevenlabs.io/app/subscription", "")
      .replace("The ElevenLabs account may be out of credits: see elevenlabs.io/app/subscription.", "");
    assert.doesNotMatch(ordinary, /elevenlabs/i, `${where} names a speech vendor instead of the profile label`);
  }
  const requests = page.prepareCalls.length;
  await toggle.click();
  assert.equal(toggle.getAttribute("aria-checked"), "false");
  assert.equal(toggle.getAttribute("aria-label"), "Read messages with device audio");
  assert.equal(toggle.title, "Device audio. Tap to use Internal voice preview.");
  assert.equal(page.el("settings-audio-source").value, "device");
  assert.equal(shown("audio-device-icon"), true, "device speech lost its phone icon");
  assert.equal(shown("audio-agent-icon"), false, "device speech still shows the cloud icon");
  assert.equal(page.prepareCalls.length, requests, "changing the source issued a network request");
  await toggle.click();
  assert.equal(toggle.getAttribute("aria-checked"), "true");
  assert.equal(toggle.getAttribute("aria-label"), "Read messages with Internal voice preview");
  assert.equal(toggle.title, "Internal voice preview. Tap to use device audio.");
  assert.equal(shown("audio-device-icon"), false, "switching back left the phone icon showing");
  assert.equal(shown("audio-agent-icon"), true, "switching back did not restore the cloud icon");
  assert.equal(page.prepareCalls.length, requests, "switching back issued a network request");
  await toggle.click();
  await readButton(page).click();
  await rows[0].dispatch("click", {});
  await page.settle();
  assert.equal(page.deviceSpeech.utterances.length, 1);
  assert.deepEqual(page.speakCalls, []);
});

test("settings offers the car-compatible agent audio source and stays in sync with the bar", async () => {
  const page = devicePage();
  page.readAloud = {
    backend: "conversation",
    label: "Internal voice preview",
    playback: "audio",
    local_only: false,
    pacing: { min: 50, max: 200, step: 1, own_max: 200 },
  };
  await signIn(page);
  const setting = page.el("settings-audio-source");
  assert.equal(setting.value, "agent");
  setting.value = "device";
  await setting.dispatch("change");
  assert.equal(page.el("audio-source").getAttribute("aria-checked"), "false");
  assert.equal(page.storage.get("vibe-talk.voice.read-audio-source"), "device");
  setting.value = "agent";
  await setting.dispatch("change");
  assert.equal(page.el("audio-source").getAttribute("aria-checked"), "true");
  assert.equal(page.storage.get("vibe-talk.voice.read-audio-source"), "agent");
});

test("settings does not offer agent audio when this server has none", async () => {
  const page = devicePage();
  await signIn(page);
  assert.equal(page.el("settings-audio-source").value, "device");
  assert.equal(page.el("settings-agent-audio").hasAttribute("hidden"), true);
  assert.equal(page.el("settings-agent-audio").hasAttribute("disabled"), true);
});

test("READ REPLACES TALK IN THE CHANNEL VIEW, and Talk comes back in the transcript", async () => {
  const page = newPage();
  await signIn(page);
  // `#1781`: the page opens on the Channel, where Read stands in Talk's place.
  assert.equal(readButton(page).hidden, false, "Read is not offered where the messages are");
  assert.equal(page.el("talk").hidden, true, "Talk is still taking room in the channel view");

  await enterVoice(page);
  assert.equal(readButton(page).hidden, true, "Read is offered over the voice transcript");
  assert.equal(page.el("talk").hidden, false);

  await showDiscord(page, [message({ id: "1000000000000000001" })]);
  assert.equal(readButton(page).hidden, false, "Read did not come back with the channel view");
  assert.equal(page.el("talk").hidden, true, "Talk followed the reader back to the channel");
});

test("tapping a message in reading mode speaks THAT message", async () => {
  const page = newPage();
  await signIn(page);
  const rows = await inReadingMode(page, [
    message({ id: "1000000000000000001", content: "first" }),
    message({ id: "1000000000000000002", content: "second" }),
  ]);

  await rows[1].dispatch("click", {});
  await page.settle();

  assert.deepEqual(readAloudMessages(page), ["1000000000000000002"], "the wrong message was read");
  assert.equal(page.players.length, 1, "no player was built");
  assert.equal(page.players[0].playCount, 1, "the audio was fetched but never played");
  assert.equal(rowState(page, 1).reading, "true", "nothing on screen says which row is speaking");
  assert.equal(rowState(page, 0).reading, "false");
});

test("the message archives itself when the audio FINISHES, and not before", async () => {
  const page = newPage();
  await signIn(page);
  const rows = await inReadingMode(page, [message({ id: "1000000000000000001", content: "first" })]);

  await rows[0].dispatch("click", {});
  await page.settle();
  assert.deepEqual(page.dismissCalls, [], "the message was archived before it had been read");

  await page.players[0].end();
  await page.settle();
  assert.deepEqual(
    page.dismissCalls,
    [{ messages: ["1000000000000000001"] }],
    "finishing the audio did not archive the message"
  );
  assert.equal(rowState(page, 0).archived, "true", "the row did not grey once it had been read");
  assert.equal(rowState(page, 0).reading, "false", "the row is still marked as speaking");
});

test("`#886 voice-page-autoplay`: on, a read heard to its end goes on to the next unread message below it, and stops at the end, on Stop, and for a read the reader starts", async () => {
  const page = newPage();
  await signIn(page);
  const ids = ["1000000000000000001", "1000000000000000002", "1000000000000000003", "1000000000000000004"];
  const rows = await inReadingMode(page, ids.map((id, at) => message({ id, content: `message ${at + 1}`,
    timestamp: `2026-08-19T05:3${at}:00.000Z` })));
  const heard = async () => { await page.players.at(-1).end(); await page.settle(); };
  // Off by default: a read heard to its end reads nothing after it. Message 2 is read now.
  assert.equal(page.el("read-autoplay").getAttribute("aria-pressed"), "false", "Autoplay is on by default");
  assert.equal(page.el("autoplay-toggle-label").text(), "Autoplay");
  await rows[1].dispatch("click", {});
  await page.settle();
  await heard();
  assert.deepEqual(readAloudMessages(page), [ids[1]], "off, a read went on");
  // On, from the action menu, and kept.
  await page.el("action-menu-open").click();
  await page.el("autoplay-toggle").click();
  await page.settle();
  assert.equal(page.el("action-menu").hidden, true, "choosing Autoplay left the menu open");
  assert.equal(page.el("read-autoplay").getAttribute("aria-pressed"), "true", "the strip's toggle does not say Autoplay is on");
  assert.equal(page.el("autoplay-toggle-label").text(), "Autoplay ↓");
  assert.equal(page.storage.get("vibe-talk.voice.autoplay"), "1", "Autoplay forward is not kept in the words it always used");
  // 1 goes on past the read 2 to 3, and 3 to 4; after 4 nothing is unread below, and nothing more is read.
  await page.el("discord-log").children[0].dispatch("click", {});
  await page.settle();
  await heard();
  assert.deepEqual(readAloudMessages(page).slice(1), [ids[0], ids[2]], "1 did not go on to 3, past the read 2");
  await heard();
  assert.deepEqual(readAloudMessages(page).slice(1), [ids[0], ids[2], ids[3]], "3 did not go on to 4");
  await heard();
  assert.equal(readAloudMessages(page).length, 4, "past the last unread message a read went on");
  assert.deepEqual(page.dismissCalls.map((call) => call.messages[0]), [ids[1], ids[0], ids[2], ids[3]],
    "a read gone on to was not marked read as a read heard to its end is");
  // Kept across a reload, the strip's toggle and the menu's word with it.
  const again = newPage(page.storage);
  await signIn(again);
  assert.equal(again.el("read-autoplay").getAttribute("aria-pressed"), "true", "a reload forgot Autoplay");
  assert.equal(again.el("autoplay-toggle-label").text(), "Autoplay ↓");
  // `#3220`: the strip's toggle cycles on through reverse before it comes back to off.
  await again.el("read-autoplay").click();
  assert.equal(again.storage.get("vibe-talk.voice.autoplay"), "reverse");
  assert.equal(again.el("autoplay-toggle-label").text(), "Autoplay ↑");
  await again.el("read-autoplay").click();
  assert.equal(again.storage.get("vibe-talk.voice.autoplay"), "0");
  assert.equal(again.el("autoplay-toggle-label").text(), "Autoplay");
});

test("`#886 voice-page-autoplay`: Stop ends the going on, and a read the reader starts goes on from where it is", async () => {
  const page = newPage(new Map([["vibe-talk.voice.autoplay", "1"]]));
  await signIn(page);
  const ids = ["1000000000000000001", "1000000000000000002", "1000000000000000003", "1000000000000000004"];
  const rows = await inReadingMode(page, ids.map((id, at) => message({ id, content: `message ${at + 1}`,
    timestamp: `2026-08-19T05:3${at}:00.000Z` })));
  assert.equal(page.el("read-autoplay").getAttribute("aria-pressed"), "true", "the kept Autoplay is not on at load");
  // Stop: the read never ends, so nothing goes on.
  await rows[0].dispatch("click", {});
  await page.settle();
  await page.el("read-aloud-stop").click();
  await page.settle();
  assert.deepEqual(readAloudMessages(page), [ids[0]]);
  assert.deepEqual(page.dismissCalls, [], "a stopped read was marked read");
  // A read the reader starts in place of another: the first never ends, and the new one goes on from itself.
  await page.el("read-aloud").click();
  await page.settle();
  await page.el("discord-log").children[0].dispatch("click", {});
  await page.settle();
  await page.el("discord-log").children[2].dispatch("click", {});
  await page.settle();
  await page.players.at(-1).end();
  await page.settle();
  assert.deepEqual(readAloudMessages(page).slice(1), [ids[0], ids[2], ids[3]], "the read started went on from somewhere else");
});

test("`#886 voice-page-autoplay`: the device voice goes on too", async () => {
  const page = devicePage(undefined, new Map([["vibe-talk.voice.autoplay", "1"]]));
  await signIn(page);
  const ids = ["1000000000000000001", "1000000000000000002"];
  const rows = await inReadingMode(page, ids.map((id, at) => message({ id, content: `Message number ${at + 1} is here.`,
    timestamp: `2026-08-19T05:3${at}:00.000Z` })));
  await rows[0].dispatch("click", {});
  await page.settle();
  page.deviceSpeech.utterances.at(-1).end();
  await page.settle();
  assert.match(String(page.deviceSpeech.utterances.at(-1).text), /Message number 2/, "the device voice did not go on to 2");
  page.deviceSpeech.utterances.at(-1).end();
  await page.settle();
  assert.deepEqual(page.dismissCalls.map((call) => call.messages[0]), ids, "a read gone on to by the device voice was not marked read");
});

test("`#3220 vibe-talk-reverse-autoplay`: a forward sweep through recent messages ends in a banner, and one click turns it backwards through what's left", async () => {
  const page = newPage();
  await signIn(page);
  const ids = [1, 2, 3, 4, 5].map((at) => `100000000000000000${at}`);
  const rows = await inReadingMode(page, ids.map((id, at) => message({ id, content: `message ${at + 1}`,
    timestamp: `2026-08-19T05:3${at}:00.000Z` })));
  const heard = async () => { await page.players.at(-1).end(); await page.settle(); };
  // The owner's sweep: start near the foot, forward from the strip's own toggle, and hear the recent pair out.
  await rows[3].dispatch("click", {});
  await page.settle();
  await page.el("read-autoplay").click();
  assert.equal(page.el("read-autoplay").text(), "Auto ↓", "the strip does not say which way the sweep runs");
  assert.equal(page.el("autoplay-turn").hidden, true, "the banner stood before any sweep ran out");
  await heard();
  assert.deepEqual(readAloudMessages(page), [ids[3], ids[4]], "forward did not go on to the newest");
  await heard();
  // Past the last unread below, with three older ones still above: the banner, and nothing read by itself.
  assert.equal(readAloudMessages(page).length, 2, "the page turned around without being asked");
  assert.equal(page.el("autoplay-turn").hidden, false, "no banner at the end of the forward sweep");
  assert.equal(page.el("autoplay-turn-title").text(), "↑ Play backwards");
  assert.equal(page.el("autoplay-turn-words").text(), "Nothing unread below · 3 unread above");
  assert.equal(page.el("status-line").hidden, true, "the archive's pill covered the banner it shares its place with");
  // One click: reverse is the kept mode now, the strip says so, and the nearest unread above is already playing.
  await page.el("autoplay-turn-go").click();
  await page.settle();
  assert.equal(page.el("autoplay-turn").hidden, true);
  assert.equal(page.storage.get("vibe-talk.voice.autoplay"), "reverse");
  assert.equal(page.el("read-autoplay").text(), "Auto ↑");
  assert.equal(page.el("read-autoplay").getAttribute("data-autoplay"), "reverse");
  assert.deepEqual(readAloudMessages(page), [ids[3], ids[4], ids[2]], "the turn did not keep playing backwards");
  // And it keeps going that way, newest first, marking each read as any heard-out read is marked.
  await heard();
  await heard();
  assert.deepEqual(readAloudMessages(page), [ids[3], ids[4], ids[2], ids[1], ids[0]]);
  await heard();
  assert.equal(page.el("autoplay-turn").hidden, true, "a banner offered a turn toward nothing unread");
  assert.deepEqual(page.dismissCalls.map((call) => call.messages[0]), [ids[3], ids[4], ids[2], ids[1], ids[0]],
    "a reverse read was not marked read as a read heard to its end is");
});

test("`#3220 vibe-talk-reverse-autoplay`: the oldest end offers its mirror, the × stops there, and a fresh read takes a standing offer down", async () => {
  const page = newPage(new Map([["vibe-talk.voice.autoplay", "reverse"]]));
  await signIn(page);
  const ids = [1, 2, 3, 4].map((at) => `100000000000000000${at}`);
  const rows = await inReadingMode(page, ids.map((id, at) => message({ id, content: `message ${at + 1}`,
    timestamp: `2026-08-19T05:3${at}:00.000Z` })));
  const heard = async () => { await page.players.at(-1).end(); await page.settle(); };
  assert.equal(page.el("autoplay-toggle-label").text(), "Autoplay ↑", "a kept reverse did not come back as reverse");
  await rows[1].dispatch("click", {});
  await page.settle();
  await heard();
  assert.deepEqual(readAloudMessages(page), [ids[1], ids[0]], "reverse did not go on to the oldest");
  await heard();
  assert.equal(page.el("autoplay-turn-title").text(), "↓ Play forwards");
  assert.equal(page.el("autoplay-turn-words").text(), "Nothing unread above · 2 unread below");
  // The × is a real stop: same mode, nothing read.
  await page.el("autoplay-turn-dismiss").click();
  await page.settle();
  assert.deepEqual([page.el("autoplay-turn").hidden, page.storage.get("vibe-talk.voice.autoplay"),
    readAloudMessages(page).length], [true, "reverse", 2]);
  // Raised again by another sweep running out, then a read the reader starts themselves takes it down.
  await page.el("discord-log").children[0].dispatch("click", {});
  await page.settle();
  await heard();
  assert.equal(page.el("autoplay-turn").hidden, false, "the oldest end raised nothing the second time");
  await page.el("discord-log").children[3].dispatch("click", {});
  await page.settle();
  assert.equal(page.el("autoplay-turn").hidden, true, "a fresh read left the old offer standing under it");
});

test("audio that FAILS archives nothing — the archive is how the reader knows what is left", async () => {
  const page = newPage();
  await signIn(page);
  const rows = await inReadingMode(page, [message({ id: "1000000000000000001" })]);

  await rows[0].dispatch("click", {});
  await page.settle();
  await page.players[0].fail();
  await page.settle();

  assert.deepEqual(page.dismissCalls, [], "a message that could not be played was filed away");
  assert.equal(rowState(page, 0).archived, "false");
  assert.equal(rowState(page, 0).reading, "false", "the row is stuck looking like it is speaking");
});

test("a read that the SERVER refuses archives nothing and says why", async () => {
  const page = newPage();
  // THE FALLBACK PATH ON PURPOSE. What is under test is a FETCH failing, and a prepared row does
  // not fetch — it is handed a URL and the failure, if there is one, arrives on the audio element
  // instead. Preparing is disabled so the wait and the refusal this covers still exist.
  page.prepareFails = true;
  await signIn(page);
  page.speakStatus = 503;
  const rows = await inReadingMode(page, [message({ id: "1000000000000000001" })]);

  await rows[0].dispatch("click", {});
  await page.settle();

  assert.equal(page.players.length, 0, "a player was built for audio that never arrived");
  assert.deepEqual(page.dismissCalls, [], "a message nobody heard was archived");
  // BOTH places, and they are not the same job. The standing panel is what survives; the status
  // line is the answer under the thumb that just tapped. A tap that reports only into a panel the
  // reader is not looking at reads as a tap that did nothing.
  assert.match(page.el("error").text(), /voice_id|configured/i, "the standing panel says nothing");
  assert.match(
    page.el("status").textContent,
    /could not read that message aloud/i,
    "the tap got no answer where the reader was looking"
  );
});

test("tapping the message that is PLAYING stops it, and stopping archives nothing", async () => {
  const page = newPage();
  await signIn(page);
  const rows = await inReadingMode(page, [message({ id: "1000000000000000001" })]);

  await rows[0].dispatch("click", {});
  await page.settle();
  await rows[0].dispatch("click", {});
  await page.settle();

  assert.equal(page.players[0].paused, true, "a second tap did not stop the audio");
  assert.deepEqual(page.dismissCalls, [], "stopping halfway filed the message away");
  assert.equal(rowState(page, 0).reading, "false");
  // NOTHING TO RELEASE ON THIS PATH, and releasing something would be the bug. A prepared row plays
  // a URL belonging to the SERVER; it is not an object URL, this page does not own it, and handing
  // it to `revokeObjectURL` would be the page confusing the two kinds of URL it now deals in.
  assert.deepEqual(
    page.revokedUrls,
    [],
    "a server URL was passed to revokeObjectURL, which owns nothing and frees nothing"
  );
});

test("...and the blob it fetched IS released, when it had to fetch one", async () => {
  // The other path, and the leak is real on it: falling back means one object URL per message, and
  // never revoking them grows with the backlog. Preparing is what usually avoids the fetch; this is
  // what happens when preparing could not.
  const page = newPage();
  page.prepareFails = true;
  await signIn(page);
  const rows = await inReadingMode(page, [message({ id: "1000000000000000001" })]);

  await rows[0].dispatch("click", {});
  await page.settle();
  assert.ok(page.speakCalls.length > 0, "the fallback never fetched, so nothing is being tested");
  await rows[0].dispatch("click", {});
  await page.settle();

  assert.equal(page.players[0].paused, true, "a second tap did not stop the audio");
  assert.equal(page.revokedUrls.length, 1, "the audio URL was never released");
});

test("THE MESSAGE BEING READ STAYS OPEN ACROSS THE POLL THAT REBUILDS THE LIST", async () => {
  // The owner watched a message he was listening to collapse mid-read and assumed a stray tap. It
  // was not. The channel re-reads itself every DISCORD_POLL_MS, `applyNewestPage` rebuilds every
  // row, and a freshly built row starts FOLDED — so a long message folded itself on the next poll,
  // every time, while its own audio was still playing.
  const page = newPage();
  await signIn(page);
  const rows = await inReadingMode(page, [
    message({ id: "1000000000000000001", content: "w".repeat(4000) }),
  ]);

  await rows[0].dispatch("click", {});
  await page.settle();
  assert.equal(row(page, 0).getAttribute("data-collapsed"), "false", "reading did not open it");

  // The poll, exactly as it happens on its own.
  await reReadChannel(page);

  assert.equal(rowState(page, 0).reading, "true", "the rebuild lost track of what was playing");
  assert.equal(
    row(page, 0).getAttribute("data-collapsed"),
    "false",
    "the message being read folded itself under the reader"
  );
});

test("the row being read says so where its author was", async () => {
  const page = newPage();
  await signIn(page);
  const rows = await inReadingMode(page, [
    message({ id: "1000000000000000001", author: "alice", author_is_bot: false }),
  ]);

  await rows[0].dispatch("click", {});
  await page.settle();
  const mark = row(page, 0).descendants().find((n) => n.className === "msg-author reading-mark");
  assert.ok(mark, "nothing in the row says it is the one being read");
  assert.equal(mark.text(), "reading");

  // ...and it goes back to naming the author once the audio is done.
  await page.players[0].end();
  await page.settle();
  assert.match(row(page, 0).text(), /alice/, "the author never came back");
  assert.doesNotMatch(row(page, 0).text(), /reading/, "the row still claims to be playing");
});

test("the reading pace is the AGENT'S until the reader chooses one", async () => {
  const page = newPage();
  await signIn(page);
  const rows = await inReadingMode(page, [message({ id: "1000000000000000001" })]);

  // THE PACE NOW TRAVELS WITH THE PREPARATION, not with the tap. It is chosen when the ticket is
  // minted so that playing one is a URL and nothing else, which is the whole point of preparing.
  assert.equal(
    page.prepareCalls[0].speed,
    null,
    "an unset pace sent 100%, overriding an agent configured to speak faster"
  );

  page.el("read-speed-box").value = "150";
  await page.el("read-speed-box").dispatch("change", {});
  await page.settle();
  // ...and a ticket minted at the OLD pace is thrown away rather than played. A reader who moves
  // the slider and hears no difference has been given the most confusing possible answer.
  assert.equal(
    page.prepareCalls[page.prepareCalls.length - 1].speed,
    1.5,
    `the chosen pace never reached the server; calls=${JSON.stringify(page.prepareCalls)}`
  );
  assert.ok(
    page.prepareCalls.length > 1,
    "changing the pace did not re-prepare, so the old pace would still be played"
  );
  assert.equal(page.storage.get("vibe-talk.voice.read-speed"), "150", "the pace was not kept");
});

test("TURNING READ-ALOUD ON PREPARES EVERY MESSAGE ON SCREEN, BEFORE ANY TAP", async () => {
  // The owner's ask: the phone already has the text of everything on screen, so the tap should be
  // the shortest possible path to audio and everything else should already have happened. This is
  // the "everything else" — one request, when the mode goes on, covering every visible row.
  const page = newPage();
  await signIn(page);
  await showDiscord(page, [
    message({ id: "1000000000000000001" }),
    message({ id: "1000000000000000002" }),
  ]);
  assert.deepEqual(page.prepareCalls, [], "something was prepared before reading mode was on");

  await page.el("read-aloud").click();
  await page.settle();

  // Turning on still prepares every message on screen in its one batch.
  assert.deepEqual(
    page.prepareCalls[0].ids,
    ["1000000000000000001", "1000000000000000002"],
    "not every message on screen was prepared"
  );
  // `#2003`: and the first message on screen starts at once — its audio
  // is generated, and no other's is spent before its tap.
  assert.equal(page.pure("readAloudOwner().nowPlaying ? readAloudOwner().nowPlaying.id : null"),
    "1000000000000000001", "turning Read on did not start the first message on screen");
  assert.ok(page.players.length >= 1, "turning Read on built no player for the first message");
  assert.deepEqual(page.speakCalls, [], "turning Read on fetched audio by the slow route");
});

test("...so the tap itself fetches NOTHING and plays the prepared URL straight away", async () => {
  // The whole latency argument in one assertion. A tap used to fetch the audio and wait for the
  // last byte of it; now it hands an already-authorised URL to the player and the browser streams.
  const page = newPage();
  await signIn(page);
  const rows = await inReadingMode(page, [message({ id: "1000000000000000001" })]);
  const preparedBefore = page.prepareCalls.length;

  await rows[0].dispatch("click", {});
  await page.settle();

  assert.deepEqual(page.speakCalls, [], "the tap still fetched the audio it had already prepared");
  assert.equal(
    page.prepareCalls.length,
    preparedBefore,
    "the tap re-prepared, so the work moved rather than being done ahead of time"
  );
  assert.match(
    page.players[0].url,
    /^\/api\/v1\/speech\/ticket-for-1000000000000000001\?selection=tap-[0-9a-f]{16}&reason=tap$/,
    "the player was not handed the prepared URL for this tap"
  );
  assert.equal(page.players[0].playCount, 1, "nothing was played");
});

test("A TAP DOES NOT WAIT FOR THE BATCH: it prepares only its own row and reads it at once", async () => {
  // `#191 read-aloud-first-lag`. The measured first read spent 1.78 s of five waiting for the
  // whole screen's preparation, because a tap joined it. Now the batch is held open for the whole
  // of this test, and the tap still plays.
  const page = newPage();
  await signIn(page);
  let releaseBatch = () => {};
  const batchHeld = new Promise((resolve) => { releaseBatch = resolve; });
  page.prepareHold = (asked) => (asked.ids.length > 1 ? batchHeld : null);
  const rows = await inReadingMode(page, [
    message({ id: "1000000000000000001", author_id: "1000000000000000011", content: "first" }),
    message({ id: "1000000000000000002", author_id: "1000000000000000012", content: "second" }),
    message({ id: "1000000000000000003", author_id: "1000000000000000013", content: "third" }),
  ]);
  assert.equal(rows.length, 3, "the fixture was drawn as one row");
  assert.equal(page.prepareCalls.length, 1, "turning Read on did not start the batch");
  assert.equal(page.prepareCalls[0].ids.length, 3);

  await rows[1].dispatch("click", {});
  await page.settle();

  assert.deepEqual(page.prepareCalls[1].ids, ["1000000000000000002"], "the tap prepared more than its row");
  assert.equal(page.players.length, 1, "the read waited for the batch");
  assert.match(page.players[0].url, /^\/api\/v1\/speech\/ticket-for-1000000000000000002\?selection=tap-/);
  assert.equal(page.players[0].playCount, 1, "nothing was played");
  assert.deepEqual(page.speakCalls, [], "the tap fell back to the slow route");
  // `#375 read-aloud-latency`. The batch gave way to the tap and starts again behind it, for the
  // rows still unprepared.
  assert.equal(page.prepareCalls.length, 3, "the batch did not start again behind the tap");
  assert.deepEqual([...page.prepareCalls[2].ids].sort(), ["1000000000000000001", "1000000000000000003"]);

  // The batch finishes behind the read, and the other rows are then ready for their own taps.
  releaseBatch();
  await page.settle();
  assert.equal(page.prepareCalls.length, 3, "the batch was asked for again");
  await rows[2].dispatch("click", {});
  await page.settle();
  assert.equal(page.prepareCalls.length, 3, "a row the batch had prepared was prepared again");
  assert.match(page.players[1].url, /^\/api\/v1\/speech\/ticket-for-1000000000000000003\?selection=tap-/);
});

test("a tap on a COMBINED row prepares every message in that row, and nothing else", async () => {
  const page = newPage();
  await signIn(page);
  page.prepareHold = (asked) => (asked.ids.length > 2 ? new Promise(() => {}) : null);
  const rows = await inReadingMode(page, [
    message({ id: "1000000000000000001", content: "first half", timestamp: "2026-08-19T04:31:00.000Z" }),
    message({ id: "1000000000000000002", content: "second half", timestamp: "2026-08-19T04:31:01.000Z" }),
    message({ id: "1000000000000000003", author_id: "1000000000000000013", content: "another",
      timestamp: "2026-08-19T05:31:00.000Z" }),
  ]);
  assert.equal(rows.length, 2, "the first two were not combined");

  await rows[0].dispatch("click", {});
  await page.settle();

  assert.ok(
    page.prepareCalls.some((call) => JSON.stringify(call.ids) === JSON.stringify(["1000000000000000001", "1000000000000000002"])),
    `the combined row was not prepared on its own: ${JSON.stringify(page.prepareCalls)}`
  );
  assert.equal(page.players.length, 1, "the combined read did not start");
  assert.match(page.players[0].url, /ticket-for-1000000000000000001\?/);
});

test("audible playback reports content-free transfer and browser timing", async () => {
  const page = newPage();
  await signIn(page);
  const rows = await inReadingMode(page, [message({ id: "1000000000000000001" })]);
  const tappedAt = page.clock();

  await rows[0].dispatch("click", {});
  await page.settle();
  page.setClock(tappedAt + 120);
  await page.players[0].loaded();
  page.setClock(tappedAt + 155);
  await page.players[0].started();
  await page.settle();

  assert.deepEqual(page.speechTimingCalls, [{
    ticket: "ticket-for-1000000000000000001",
    timing: {
      tap_to_play_ms: 0,
      request_to_loaded_ms: 120,
      loaded_to_playing_ms: 35,
      tap_to_audible_ms: 155,
    },
    keepalive: true,
  }]);
  assert.doesNotMatch(
    JSON.stringify(page.speechTimingCalls),
    /message content|api-token|authorization/i,
    "the playback report carried content or credentials"
  );
});

test("...and a message that could not be prepared still reads, by the older slower route", async () => {
  // Preparing is an OPTIMISATION and has to fail like one. A server too old to know the route, or a
  // request that lost a race with a scroll, must cost speed and never the feature.
  const page = newPage();
  page.prepareFails = true;
  await signIn(page);
  const rows = await inReadingMode(page, [message({ id: "1000000000000000001" })]);

  await rows[0].dispatch("click", {});
  await page.settle();

  assert.deepEqual(
    page.speakCalls,
    ["1000000000000000001"],
    "preparing failed and took read-aloud down with it"
  );
  assert.equal(page.players[0].playCount, 1, "nothing was played on the fallback path");
});

test("a read Autoplay started that fails says so, with the reason the server kept behind a tunnel's own page", async () => {
  const { page, rows } = await cloudReadPage();
  page.el("read-autoplay").click();
  await rows[0].dispatch("click", {});
  await page.settle();
  const stream = page.audioStreams.at(-1);
  stream.controller.bytes(joined(wavHeader(24000, 1), loudPcm(2400)));
  await page.settle();
  // The next one is refused, and the tunnel's page took the place of the server's reason.
  page.ticketStatus = 502;
  page.ticketRefusal = null;
  page.ticketFailure = { error: "elevenlabs_error", detail: "elevenlabs returned HTTP 400: invalid speed" };
  stream.controller.drop();
  await page.settle();
  for (const source of page.audio.sources) source.onended();
  await page.settle();
  assert.match(page.el("status").textContent,
    /^Autoplay went on to the next message\. Cloud voice: elevenlabs returned HTTP 400: invalid speed\. The message was not archived\.$/);
  assert.deepEqual(page.dismissCalls, [{ messages: ["1000000000000000001"] }], "only the message heard is archived");
});

test("a message the first prepare answer left out is asked for again, and read with its blocks", async () => {
  // The slower route reads a message whole: no block, so no sentence lit and nothing to step.
  const page = newPage();
  page.prepareMisses = 1000;
  await signIn(page);
  const rows = await inReadingMode(page, [message({ id: "1000000000000000001" })]);
  page.prepareMisses = 1;

  await rows[0].dispatch("click", {});
  await page.settle();

  assert.deepEqual(page.speakCalls, [], "one late lookup sent the read to the slower route");
  assert.equal(readAloudMessages(page).length + page.audioStreams.length, 1, "the message was not read");

  // Left out every time, it is still read.
  const never = newPage();
  never.prepareMisses = 1000;
  await signIn(never);
  const [row] = await inReadingMode(never, [message({ id: "1000000000000000001" })]);
  await row.dispatch("click", {});
  await never.settle();
  assert.deepEqual(never.speakCalls, ["1000000000000000001"]);
});

// --- `#376 read-aloud-blocks`: a long message read block by block -----------------------------------

/**
 * A message of three blocks as the server renders it: a paragraph, a list of two items. The
 * server's own walk of the same HTML (`html_block_kinds` in src/render.rs) finds these kinds.
 */
const BLOCKED_HTML = "<p>The run finished.</p>\n<ul>\n<li>the budget landed</li>\n<li>the rewrite is a draft</li>\n</ul>\n";
const BLOCKED_KINDS = [{ kind: "paragraph", spoken: true }, { kind: "item", spoken: true },
  { kind: "item", spoken: true }];
const BLOCKED_ID = "1000000000000000001";

/** A page in Read with one message of three blocks prepared as such, streamed into Web Audio. */
async function blockedRead(options = {}) {
  const page = newPage(options.store);
  page.enableStreamedAudio();
  page.enableAbort();
  if (options.mediaSession) page.enableMediaSession();
  page.speechBlocks[BLOCKED_ID] = options.kinds || BLOCKED_KINDS;
  await signIn(page);
  const rows = await inReadingMode(page, [
    message({ id: BLOCKED_ID, content: options.content || "The run finished.\n\n- the budget landed\n- the rewrite is a draft",
      content_html: options.html || BLOCKED_HTML }),
    message({ id: "1000000000000000002", author_id: "1000000000000000012", content: "one block" }),
  ]);
  return { page, rows };
}

const blockOf = (url) => new URL(url, "http://page").searchParams.get("block");
const selectionOf = (url) => new URL(url, "http://page").searchParams.get("selection");
const reasonOf = (url) => new URL(url, "http://page").searchParams.get("reason");

/** Every element in `node`, depth first. */
const everyElement = (node) => (node.children || []).flatMap((kid) => [kid, ...everyElement(kid)]);

/** The tag and text of the element lit as the block being read in `row`, or "" when none is. */
function litBlock(row) {
  const lit = everyElement(row).filter((node) => node.getAttribute && node.getAttribute("data-reading-block") === "current");
  assert.ok(lit.length <= 1, "more than one block is lit");
  return lit.length === 0 ? "" : `${String(lit[0].tagName).toLowerCase()}:${lit[0].text().trim()}`;
}

/** The block elements of `row`'s first message, in order: the fixture's p, li, li. */
function blockElements(row) {
  const body = everyElement(row).find((node) => node.className === "md");
  return everyElement(body).filter((node) => ["p", "li"].includes(String(node.tagName).toLowerCase()));
}

/** Feed stream `at` a header and `frames` samples at 1 kHz, then end it. */
async function speakBlock(page, at, frames = 100) {
  const stream = page.audioStreams[at];
  stream.controller.bytes(joined(wavHeader(1000, 1), pcm(...new Array(frames).fill(0x2000))));
  await page.settle();
  stream.controller.drop();
  await page.settle();
}

/**
 * The message tests/read_aloud_blocks_browser.py walks: its text, the HTML the server renders it as
 * (src/render.rs's tests hold the two together), the blocks the server lists, and the element each
 * is drawn as.
 */
const BLOCKS_FIXTURE = JSON.parse(readFileSync(join(WEB, "..", "tests", "fixtures", "read_aloud_blocks.json"), "utf8"));

test("a fast provider buys at most two future blocks while the clock stands still", async () => {
  const { page, rows } = await blockedRead({ content: BLOCKS_FIXTURE.content, html: BLOCKS_FIXTURE.html,
    kinds: BLOCKS_FIXTURE.blocks.map((kind) => ({ kind, spoken: true })) });
  await rows[0].dispatch("click", {});
  await page.settle();
  for (let at = 0; at < 3; at += 1) await speakBlock(page, at, 1000);
  assert.equal(page.audio.currentTime, 0);
  assert.deepEqual(page.audioStreams.map((stream) => blockOf(stream.url)), ["0", "1", "2"]);
  const scheduled = page.audio.sources.filter((source) => source.buffer.getChannelData(0)[0] !== 0);
  const due = scheduled[1].startedAt;
  page.audio.currentTime = due + 0.01;
  page.expireTimers(announceWakeupMs(due, 0, 0));
  await page.settle();
  assert.deepEqual(page.audioStreams.map((stream) => blockOf(stream.url)), ["0", "1", "2", "3"]);
});

test("THE PAGE FINDS, in the server's rendering of a long message, exactly the blocks the server lists", async () => {
  // The two halves of one rule: the server walks its tree and its HTML, the page walks the body it
  // drew. Stepped through with Next, every block lit is the element the fixture says, in order.
  const { page, rows } = await blockedRead({ content: BLOCKS_FIXTURE.content, html: BLOCKS_FIXTURE.html,
    kinds: BLOCKS_FIXTURE.blocks.map((kind) => ({ kind, spoken: true })) });
  await rows[0].dispatch("click", {});
  await page.settle();
  const lit = [];
  for (let at = 0; at < BLOCKS_FIXTURE.blocks.length; at += 1) {
    lit.push(litBlock(page.el("discord-log").children[0]).split(":")[0]);
    await page.el("read-next").click();
    await page.settle();
  }
  assert.deepEqual(lit, BLOCKS_FIXTURE.elements);
});

test("A MESSAGE PREPARED IN BLOCKS IS READ BLOCK BY BLOCK, the next asked for once the current has audio", async () => {
  // The owner listens to long messages in the car, and one read as a single stretch gave him no way
  // to see or change where he was in it.
  const { page, rows } = await blockedRead();
  await rows[0].dispatch("click", {});
  await page.settle();
  assert.equal(page.audioStreams.length, 1, "more than the first block was asked for before any audio");
  assert.equal(blockOf(page.audioStreams[0].url), "0");
  page.audioStreams[0].controller.bytes(joined(wavHeader(1000, 1), pcm(0x2000, 0x2000)));
  await page.settle();
  // On a voice with one session the next block queues behind this one and is generated the moment
  // it is: asked for now, it is there when this one ends.
  assert.equal(page.audioStreams.length, 2, "the next block was not asked for when the first had audio");
  assert.equal(blockOf(page.audioStreams[1].url), "1");
  assert.equal(selectionOf(page.audioStreams[1].url), selectionOf(page.audioStreams[0].url),
    "the blocks of one read were asked for under two selections, so the second would cut off the first");
  // ONE ahead: the next block's own audio, before it plays, asks for nothing more. A provider that
  // serves reads side by side would otherwise be asked for the whole message at once.
  page.audioStreams[1].controller.bytes(joined(wavHeader(1000, 1), pcm(0x2000, 0x2000)));
  await page.settle();
  assert.equal(page.audioStreams.length, 2, "more than one block ahead was asked for");
});

test("the next block is scheduled to BEGIN WHERE THE CURRENT ONE ENDS, so the boundary has no gap", async () => {
  const { page, rows } = await blockedRead();
  await rows[0].dispatch("click", {});
  await page.settle();
  // Block 1's audio arrives while block 0 is still being received.
  page.audioStreams[0].controller.bytes(joined(wavHeader(1000, 1), pcm(...new Array(100).fill(0x2000))));
  await page.settle();
  page.audioStreams[1].controller.bytes(joined(wavHeader(1000, 1), pcm(...new Array(80).fill(0x2000))));
  await page.settle();
  const before = page.audio.sources.length;
  assert.equal(before, 2, "the next block played before the current one had all arrived");
  page.audioStreams[0].controller.drop();
  await page.settle();
  // The first block starts cold, so its pre-roll silence precedes it (`#1800`); the next block
  // is the one whose start this test pins to the current one's end.
  const spoken = [...page.audio.sources].filter((source) => source.buffer.getChannelData(0)[0] !== 0)
    .sort((a, b) => a.startedAt - b.startedAt);
  const [first, second] = spoken;
  assert.ok(second, "the next block was not scheduled once the current one had all arrived");
  const end = first.startedAt + first.buffer.duration;
  assert.ok(Math.abs(second.startedAt - end) < 1e-9,
    `the next block starts at ${second.startedAt}, the current ends at ${end}: a gap at the boundary`);

  // THE CONTROL: a block whose audio comes after the one before has finished playing cannot begin
  // where it ended, and starts the cushion ahead of now instead — cold again, so its pre-roll
  // silence opens the cushion and its speech follows the silence. The check above can tell the two.
  page.audio.currentTime = second.startedAt + second.buffer.duration + 1;
  page.audioStreams[1].controller.drop();
  await page.settle();
  page.audioStreams[2].controller.bytes(joined(wavHeader(1000, 1), pcm(0x2000, 0x2000)));
  await page.settle();
  const [lateSilence, third] = page.audio.sources.slice(-2).sort((a, b) => a.startedAt - b.startedAt);
  assert.ok(Math.abs(lateSilence.startedAt - (page.audio.currentTime + 0.5)) < 1e-9,
    `a late block's pre-roll started at ${lateSilence.startedAt} with the clock at ${page.audio.currentTime}`);
  assert.ok(Math.abs(third.startedAt - (lateSilence.startedAt + lateSilence.buffer.duration)) < 1e-9,
    `a late block started at ${third.startedAt}, not after its pre-roll at ${lateSilence.startedAt + lateSilence.buffer.duration}`);
});

test("`#1800 vibe-talk-read-aloud-chunk-start-clipping`: a cold chunk is preceded by silence, its first samples still delivered", async () => {
  const { page, rows } = await blockedRead();
  await rows[0].dispatch("click", {});
  await page.settle();
  page.audioStreams[0].controller.bytes(joined(wavHeader(1000, 1), pcm(...new Array(100).fill(0x2000))));
  await page.settle();
  const [silence, speech] = [...page.audio.sources].sort((a, b) => a.startedAt - b.startedAt);
  assert.ok(silence && speech, "the first chunk produced fewer than two scheduled sources");
  const silentSamples = silence.buffer.getChannelData(0);
  assert.ok(silentSamples.every((sample) => sample === 0), "the pre-roll buffer is not silence");
  assert.ok(Math.abs(silence.buffer.duration - 0.3) < 1e-9, `the pre-roll is ${silence.buffer.duration}s, not 0.3s`);
  assert.ok(Math.abs(speech.startedAt - (silence.startedAt + silence.buffer.duration)) < 1e-9,
    `speech starts at ${speech.startedAt}, not right after the pre-roll at ${silence.startedAt + silence.buffer.duration}`);
  assert.equal(speech.buffer.getChannelData(0)[0], 0x2000 / 0x8000, "the first sample of the chunk was dropped or altered");
  // A block continuing gaplessly from this one gets no padding: only its speech is scheduled.
  page.audioStreams[0].controller.drop();
  await page.settle();
  page.audioStreams[1].controller.bytes(joined(wavHeader(1000, 1), pcm(...new Array(80).fill(0x2000))));
  await page.settle();
  page.audioStreams[1].controller.drop();
  await page.settle();
  const next = page.audio.sources[2];
  assert.ok(next, "the gapless block was not scheduled");
  assert.equal(next.buffer.getChannelData(0)[0], 0x2000 / 0x8000, "the gapless block opens with padding, not its first sample");
  assert.ok(Math.abs(next.startedAt - (speech.startedAt + speech.buffer.duration)) < 1e-9,
    `the gapless block starts at ${next.startedAt}, not where its predecessor ends at ${speech.startedAt + speech.buffer.duration}`);
});

test("`#1800 vibe-talk-read-aloud-chunk-start-clipping`: nothing is scheduled on a suspended clock; the pre-roll is placed after resume", async () => {
  const { page, rows } = await blockedRead();
  await rows[0].dispatch("click", {});
  await page.settle();
  page.audio.state = "suspended";
  page.audioStreams[0].controller.bytes(joined(wavHeader(1000, 1), pcm(...new Array(100).fill(0x2000))));
  await page.settle();
  const [silence, speech] = [...page.audio.sources].sort((a, b) => a.startedAt - b.startedAt);
  assert.ok(silence && speech, "no pre-roll or speech was scheduled after the context resumed");
  assert.equal(page.audio.state, "running", "the context was never resumed");
  assert.ok(Math.abs(silence.startedAt - (page.audio.currentTime + 0.5)) < 1e-9,
    `the pre-roll starts at ${silence.startedAt}, not the lead ahead of the resumed clock at ${page.audio.currentTime}`);
  assert.ok(Math.abs(speech.startedAt - (silence.startedAt + 0.3)) < 1e-9,
    `speech starts at ${speech.startedAt}, not after the pre-roll`);
});

test("THE BLOCK BEING READ IS LIT and the row counts it, 'reading 1 of 3', with Previous and Next shown", async () => {
  const { page, rows } = await blockedRead();
  await rows[0].dispatch("click", {});
  await page.settle();
  const row = page.el("discord-log").children[0];
  assert.equal(litBlock(row), "p:The run finished.");
  const mark = row.descendants().find((n) => n.className === "msg-author reading-mark");
  assert.equal(mark.text(), "reading 1 of 3");
  assert.equal(page.el("read-steer").hidden, false, "the steering strip is not shown");
  assert.equal(page.el("read-steer-count").text(), "1 of 3");
  assert.equal(page.el("read-next").disabled, false);

  // The light moves when the next block is HEARD, not when it is asked for. All three blocks
  // are scheduled first, as a voice generating faster than it speaks schedules them, because
  // the audio clock only starts moving below and a block scheduled after it had passed its
  // predecessor's end would start cold instead of where that predecessor ends.
  // Block 0's speech is due 0.8 s from now (the cushion plus its cold-start pre-roll, `#1800`),
  // each block is 0.1 s long, and the rest follow without a gap.
  page.audioStreams[0].controller.bytes(joined(wavHeader(1000, 1), pcm(...new Array(100).fill(0x2000))));
  await page.settle();
  page.audioStreams[1].controller.bytes(joined(wavHeader(1000, 1), pcm(...new Array(100).fill(0x2000))));
  await page.settle();
  page.audioStreams[0].controller.drop();
  await page.settle();
  page.audioStreams[2].controller.bytes(joined(wavHeader(1000, 1), pcm(...new Array(100).fill(0x2000))));
  await page.settle();
  page.audioStreams[1].controller.drop();
  await page.settle();
  assert.equal(litBlock(row), "p:The run finished.", "the light moved before any block was heard");
  // The clock reaches block 0, and then block 1 where block 0's speech ends. `#3398`: a timer
  // firing on its own isn't what's heard, so the audio clock moves with each wakeup, as it
  // would in a browser.
  page.audio.currentTime = 0.8;
  assert.equal(page.expireTimers(800), 1, "nothing waited for block 0 to be heard");
  await page.settle();
  assert.equal(litBlock(row), "p:The run finished.", "the light moved before the next block was heard");
  page.audio.currentTime = 0.9;
  assert.equal(page.expireTimers(900), 1, "nothing waited for block 1 to be heard");
  await page.settle();
  assert.equal(litBlock(row), "li:the budget landed");
  assert.equal(page.el("read-steer-count").text(), "2 of 3");
  assert.equal(row.descendants().find((n) => n.className === "msg-author reading-mark").text(), "reading 2 of 3");

  // A PAUSE holds the light where the voice is: block 2 is due on the audio clock, and the clock
  // has stopped at 0.9 s, a tenth of a second short of it.
  page.audio.state = "suspended";
  assert.equal(page.expireTimers(1000), 1, "nothing waited for block 2 to be heard");
  await page.settle();
  assert.equal(litBlock(row), "li:the budget landed", "the light moved on while the audio was paused");
  page.audio.state = "running";
  assert.equal(page.expireTimers(250), 1, "nothing looked again once the audio played on");
  await page.settle();
  assert.equal(litBlock(row), "li:the budget landed", "the light moved before the clock reached block 2");
  page.audio.currentTime = 1.0;
  assert.equal(page.expireTimers(100), 1, "nothing looked again as block 2 came due");
  await page.settle();
  assert.equal(litBlock(row), "li:the rewrite is a draft");

  // ...and is lit again on a row the poll rebuilds under it.
  await reReadChannel(page);
  assert.equal(litBlock(page.el("discord-log").children[0]), "li:the rewrite is a draft", "the rebuild lost the light");
});

/** The wakeup `announceAt` arms for a block due at `due`, seen from an audio clock at `clock`. */
const announceWakeupMs = (due, latency, clock) => Math.max(1, Math.round((due + latency - clock) * 1000));

/**
 * `#3398 highlighted-paragraph-hold`. A three-block read whose whole audio has arrived and been
 * scheduled before the audio clock moves at all: a minute a block (600 frames at 10 a second,
 * since duration is the fact that matters), through the drained cascade that starts each block
 * where the one before it ends, however far ahead that is. `due` is where each block's speech
 * was actually scheduled, read back off the sources rather than assumed from the cushion.
 */
async function readScheduledMinutesAhead({ outputLatency = 0 } = {}) {
  const { page, rows } = await blockedRead();
  await rows[0].dispatch("click", {});
  await page.settle();
  page.audio.outputLatency = outputLatency;
  const feed = async (at) => {
    page.audioStreams[at].controller.bytes(joined(wavHeader(10, 1), pcm(...new Array(600).fill(0x2000))));
    await page.settle();
  };
  const drop = async (at) => {
    page.audioStreams[at].controller.drop();
    await page.settle();
  };
  await feed(0);
  await feed(1);
  await drop(0);
  await feed(2);
  await drop(1);
  await drop(2);
  const spoken = [...page.audio.sources].filter((source) => source.buffer.getChannelData(0)[0] !== 0)
    .sort((a, b) => a.startedAt - b.startedAt);
  assert.equal(spoken.length, 3, "the premise: the cascade didn't schedule all three blocks ahead");
  assert.ok(spoken[1].startedAt - spoken[0].startedAt > 59 && spoken[2].startedAt - spoken[1].startedAt > 59,
    "the premise: the later blocks aren't minutes ahead of the clock");
  assert.equal(page.audio.currentTime, 0, "the premise: the audio clock moved while the blocks were scheduling");
  return { page, due: spoken.map((source) => source.startedAt), row: () => page.el("discord-log").children[0] };
}

test("`#3398 highlighted-paragraph-hold`: a pause that outlasts the wall timers of blocks scheduled minutes ahead lights none of them until the audio clock reaches each", async () => {
  const { page, due, row } = await readScheduledMinutesAhead();
  // Two seconds in, block 0 is the one being heard.
  page.audio.currentTime = 2;
  assert.equal(page.expireTimers(announceWakeupMs(due[0], 0, 0)), 1, "nothing waited for block 0 to be heard");
  await page.settle();
  assert.equal(litBlock(row()), "p:The run finished.");

  // Pause from the Read button, then let five minutes of wall time go by while the audio clock
  // stands still: both future blocks' timers run out under the hold, and so does the bounded
  // poll each of them rearms. Neither is heard, so neither lights.
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(page.audio.state, "suspended", "the premise: Pause didn't stop the audio clock");
  assert.equal(page.el("read-aloud-label").text(), "Resume");
  page.setClock(page.clock() + 5 * 60_000);
  assert.equal(page.expireTimers(announceWakeupMs(due[1], 0, 0)), 1, "nothing waited for block 1 to be heard");
  assert.equal(page.expireTimers(announceWakeupMs(due[2], 0, 0)), 1, "nothing waited for block 2 to be heard");
  await page.settle();
  assert.equal(page.expireTimers(250), 2, "the held blocks didn't look again");
  await page.settle();
  assert.equal(page.audio.currentTime, 2, "the held audio clock moved");
  assert.equal(litBlock(row()), "p:The run finished.", "the light moved on while the read was held");
  assert.equal(page.el("read-steer-count").text(), "1 of 3");

  // Resuming doesn't announce them either. This is the reported bug: the held check used to
  // leave no trace, so the first poll after Resume said `playing` for blocks minutes away.
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(page.audio.state, "running", "Resume didn't start the audio clock again");
  assert.equal(page.expireTimers(250), 2, "nothing looked again once the read resumed");
  await page.settle();
  assert.equal(litBlock(row()), "p:The run finished.", "Resume lit a block the voice hadn't reached");
  assert.equal(page.el("read-steer-count").text(), "1 of 3");

  // Each block lights only when the clock reaches it. A wakeup arriving two seconds early
  // rearms for the two seconds left rather than deciding anything.
  const wakeups = [announceWakeupMs(due[1], 0, 2), announceWakeupMs(due[2], 0, 2)];
  page.audio.currentTime = due[1] - 2;
  assert.equal(page.expireTimers(wakeups[0]), 1, "block 1 had no wakeup after Resume");
  await page.settle();
  assert.equal(litBlock(row()), "p:The run finished.", "an early wakeup lit block 1");
  page.audio.currentTime = due[1];
  assert.equal(page.expireTimers(2000), 1, "block 1 didn't look again when it came due");
  await page.settle();
  assert.equal(litBlock(row()), "li:the budget landed");
  page.audio.currentTime = due[2] - 2;
  assert.equal(page.expireTimers(wakeups[1]), 1, "block 2 had no wakeup after Resume");
  await page.settle();
  assert.equal(litBlock(row()), "li:the budget landed", "an early wakeup lit block 2");
  page.audio.currentTime = due[2];
  assert.equal(page.expireTimers(2000), 1, "block 2 didn't look again when it came due");
  await page.settle();
  assert.equal(litBlock(row()), "li:the rewrite is a draft");
  assert.equal(page.el("read-steer-count").text(), "3 of 3");
});

test("`#3398 highlighted-paragraph-hold`: a pause that begins and ends before a scheduled block's timer fires doesn't light it early, and a changed output latency is reread", async () => {
  const { page, due, row } = await readScheduledMinutesAhead({ outputLatency: 0.25 });
  page.audio.currentTime = 2;
  assert.equal(page.expireTimers(announceWakeupMs(due[0], 0.25, 0)), 1, "nothing waited for block 0 to be heard");
  await page.settle();
  assert.equal(litBlock(row()), "p:The run finished.");

  // The whole pause fits between the future blocks' scheduling and their timers firing, so no
  // check ever sees the read held or the clock suspended: the state the old code waited for
  // never appears. The route to the speaker also gets slower under the pause, as a Bluetooth
  // sink taking over would make it.
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(page.audio.state, "suspended", "the premise: Pause didn't stop the audio clock");
  page.setClock(page.clock() + 3 * 60_000);
  page.audio.outputLatency = 0.75;
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(page.audio.state, "running", "Resume didn't start the audio clock again");
  assert.equal(page.audio.currentTime, 2, "the held audio clock moved");

  // Now the original wall timers run out, minutes of audio before their blocks. Each wakeup
  // rearms for what's actually left, new latency included, and the light stays where the
  // voice is.
  assert.equal(page.expireTimers(announceWakeupMs(due[1], 0.25, 0)), 1, "nothing waited for block 1 to be heard");
  assert.equal(page.expireTimers(announceWakeupMs(due[2], 0.25, 0)), 1, "nothing waited for block 2 to be heard");
  await page.settle();
  assert.equal(litBlock(row()), "p:The run finished.", "a wall timer spent by the pause lit a future block");
  assert.equal(page.el("read-steer-count").text(), "1 of 3");

  // A block's first sample being due isn't it reaching the speaker: at `due` itself a wakeup
  // still waits out the latency the route has now, and only the clock reaching `due` plus
  // that latency lights it.
  page.audio.currentTime = due[1];
  assert.equal(page.expireTimers(announceWakeupMs(due[1], 0.75, 2)), 1, "block 1 had no wakeup after its timer ran out");
  await page.settle();
  assert.equal(litBlock(row()), "p:The run finished.", "block 1 lit before its samples reached the speaker");
  page.audio.currentTime = due[1] + 0.75;
  assert.equal(page.expireTimers(750), 1, "block 1 didn't look again as it reached the speaker");
  await page.settle();
  assert.equal(litBlock(row()), "li:the budget landed");
  page.audio.currentTime = due[2];
  assert.equal(page.expireTimers(announceWakeupMs(due[2], 0.75, 2)), 1, "block 2 had no wakeup after its timer ran out");
  await page.settle();
  assert.equal(litBlock(row()), "li:the budget landed", "block 2 lit before its samples reached the speaker");
  page.audio.currentTime = due[2] + 0.75;
  assert.equal(page.expireTimers(750), 1, "block 2 didn't look again as it reached the speaker");
  await page.settle();
  assert.equal(litBlock(row()), "li:the rewrite is a draft");
  assert.equal(page.el("read-steer-count").text(), "3 of 3");
});

test("`#3398 highlighted-paragraph-hold`: an interrupted clock polls at a bounded rate, a context naming no state is judged by its clock, and a closed one is given up", async () => {
  const { page, due, row } = await readScheduledMinutesAhead();
  // Each block below is five milliseconds from due when its wakeup fires, which is where a
  // frozen clock would spin: what's left never gets any smaller, so a check that trusted it
  // would rearm a five-millisecond timer for as long as the freeze lasted.
  //
  // A context that names no state at all first. Nothing will ever name it running either, so
  // reading silence as stopped would poll it for good and never announce the block; its clock
  // decides instead, and the wakeup rearms for the five milliseconds actually left.
  delete page.audio.state;
  page.audio.currentTime = due[0] - 0.005;
  assert.equal(page.expireTimers(announceWakeupMs(due[0], 0, 0)), 1, "nothing waited for block 0 to be heard");
  page.audio.currentTime = due[0];
  assert.equal(page.expireTimers(5), 1, "a context naming no state was treated as stopped");
  await page.settle();
  assert.equal(litBlock(row()), "p:The run finished.");

  // Safari's `interrupted`: the clock is frozen, but the read isn't held and the context isn't
  // suspended, so the suspended-only check saw neither. The poll is the bounded one, it stays
  // bounded while the interruption lasts, and it announces nothing.
  page.audio.state = "interrupted";
  page.audio.currentTime = due[1] - 0.005;
  assert.equal(page.expireTimers(announceWakeupMs(due[1], 0, 0)), 1, "nothing waited for block 1 to be heard");
  assert.equal(page.expireTimers(5), 0, "an interrupted clock rearmed a timer for time it isn't keeping");
  await page.settle();
  assert.equal(litBlock(row()), "p:The run finished.", "the light moved on while the clock was interrupted");
  assert.equal(page.expireTimers(250), 1, "the interrupted block didn't look again");
  assert.equal(page.expireTimers(5), 0, "the interrupted poll didn't stay bounded");
  await page.settle();
  assert.equal(litBlock(row()), "p:The run finished.");

  // The interruption ends with the clock still five milliseconds short: that check rearms for
  // what's left, and the block lights when the clock reaches it.
  page.audio.state = "running";
  assert.equal(page.expireTimers(250), 1, "nothing looked again once the interruption ended");
  page.audio.currentTime = due[1];
  assert.equal(page.expireTimers(5), 1, "block 1 didn't look again when it came due");
  await page.settle();
  assert.equal(litBlock(row()), "li:the budget landed");

  // Closed is terminal, so it isn't polled either: the context never resumes and this player's
  // samples won't sound on it, which leaves a poll nothing to wait for and an announcement
  // nothing to announce. The light stays on the last block that was heard.
  page.audio.state = "closed";
  page.audio.currentTime = due[2] - 0.005;
  assert.equal(page.expireTimers(announceWakeupMs(due[2], 0, 0)), 1, "nothing waited for block 2 to be heard");
  assert.equal(page.expireTimers(5), 0, "a closed clock rearmed a timer for time it isn't keeping");
  assert.equal(page.expireTimers(250), 0, "a closed context was polled for a resume that can't come");
  await page.settle();
  assert.equal(litBlock(row()), "li:the budget landed", "a block lit on a context that never played it");
  assert.equal(page.el("read-steer-count").text(), "2 of 3");
});

test("`#2058 vibe-talk-reader-arrows-instant`: an arrow press paints its block before slow speech answers, rapid presses land right, stale audio never plays", async () => {
  const { page, rows } = await blockedRead();
  await rows[0].dispatch("click", {});
  await page.settle();
  const row = () => page.el("discord-log").children[0];
  assert.equal(litBlock(row()), "p:The run finished.");
  // Slow fake TTS: tickets expired, the re-prepare held open indefinitely.
  page.setClock(page.clock() + 601_000);
  let releasePrepare = () => {};
  page.prepareHold = () => new Promise((resolve) => { releasePrepare = resolve; });
  const streamsBefore = page.audioStreams.length;
  // The press itself, with no settle: the highlight and count have already moved.
  await page.el("read-next").click();
  assert.equal(litBlock(row()), "li:the budget landed", "Next did not paint its block while speech was still preparing");
  assert.equal(page.el("read-steer-count").text(), "2 of 3", "the strip count did not move with the paint");
  // A second press while the first restart is still in flight lands on the next block.
  await page.el("read-next").click();
  assert.equal(litBlock(row()), "li:the rewrite is a draft", "a rapid second press did not land on its block");
  assert.equal(page.el("read-steer-count").text(), "3 of 3");
  releasePrepare();
  page.prepareHold = null;
  await page.settle();
  // Only the final position's audio is ever started: nothing was played for block 2.
  const started = page.audioStreams.slice(streamsBefore).map((stream) => blockOf(stream.url));
  assert.deepEqual(started, ["2"], `stale audio was started for a superseded position: ${started}`);
  assert.equal(litBlock(row()), "li:the rewrite is a draft", "the rebuilt read lost the painted block");
  // Back, paused: the paint still moves at once, with the voice held.
  await page.el("read-aloud").click();
  await page.settle();
  page.setClock(page.clock() + 601_000);
  page.prepareHold = () => new Promise((resolve) => { releasePrepare = resolve; });
  await page.el("read-prev").click();
  assert.equal(litBlock(row()), "li:the budget landed", "Previous while paused did not paint its block at once");
  releasePrepare();
  page.prepareHold = null;
  await page.settle();
  assert.equal(litBlock(row()), "li:the budget landed", "the held read did not take over the painted block");
});

test("a tap on ANOTHER block of the message being read jumps there; on the block being read, stops it", async () => {
  const { page, rows } = await blockedRead();
  await rows[0].dispatch("click", {});
  await page.settle();
  const row = page.el("discord-log").children[0];
  const [, , last] = blockElements(row);
  const first = page.audioStreams[0];
  await row.dispatch("click", { target: last });
  await page.settle();
  assert.equal(first.options.signal.aborted, true, "the read before the jump was left open");
  const jumped = page.audioStreams.at(-1);
  assert.equal(blockOf(jumped.url), "2", "the jump did not ask for the block tapped");
  assert.notEqual(selectionOf(jumped.url), selectionOf(first.url),
    "the jump reused the old selection, so the server would queue it behind the old read");
  assert.equal(litBlock(page.el("discord-log").children[0]), "li:the rewrite is a draft");
  assert.equal(page.el("read-steer-count").text(), "3 of 3");
  assert.equal(page.el("read-next").disabled, false, "Next is not offered on the last block, where it finishes the read");

  await page.el("discord-log").children[0].dispatch("click", { target: blockElements(page.el("discord-log").children[0])[2] });
  await page.settle();
  assert.equal(jumped.options.signal.aborted, true, "a tap on the block being read did not stop it");
  assert.equal(page.el("read-steer").hidden, true, "the strip outlived the read");
  assert.equal(litBlock(page.el("discord-log").children[0]), "", "a block stayed lit after the read stopped");
});

test("Previous and Next move the read a block at a time; Previous on the first block starts it again", async () => {
  const { page, rows } = await blockedRead();
  await rows[0].dispatch("click", {});
  await page.settle();
  await page.el("read-next").click();
  await page.settle();
  assert.equal(blockOf(page.audioStreams.at(-1).url), "1");
  assert.equal(page.el("read-steer-count").text(), "2 of 3");
  await page.el("read-next").click();
  await page.settle();
  assert.equal(page.el("read-steer-count").text(), "3 of 3");
  await page.el("read-prev").click();
  await page.settle();
  assert.equal(page.el("read-steer-count").text(), "2 of 3");
  await page.el("read-prev").click();
  await page.settle();
  await page.el("read-prev").click();
  await page.settle();
  assert.equal(page.el("read-steer-count").text(), "1 of 3");
  assert.equal(blockOf(page.audioStreams.at(-1).url), "0", "Previous on the first block did not start it again");
  // Next on the last block finishes the message (owner reply 205): with Autoplay
  // off it stops and marks the message read, asking for nothing more.
  await page.el("read-next").click();
  await page.settle();
  await page.el("read-next").click();
  await page.settle();
  assert.equal(page.el("read-steer-count").text(), "3 of 3");
  assert.equal(page.el("read-next").disabled, false, "Next is not offered on the last block, where it finishes the read");
  const dismissedBefore = page.dismissCalls.length;
  await page.el("read-next").click();
  await page.settle();
  assert.ok(page.dismissCalls.length > dismissedBefore, "Next on the last block did not finish the message");
  // `#2864 vibe-talk-react-keeps-reading`: the strip stays for React's moment after the read, then goes.
  assert.equal(page.el("read-steer").hidden, false, "the strip went from under the thumb as the read finished");
  page.expireTimers(sourceConstant("READ_END_REACT_MS"));
  await page.settle();
  assert.equal(page.el("read-steer").hidden, true, "the strip outlived the finished read");
});

test("`#1035 read-next-finish`: with Autoplay on, Next on the last block finishes and goes on to the next message", async () => {
  const { page, rows } = await blockedRead({ store: new Map([["vibe-talk.voice.autoplay", "1"]]) });
  await rows[0].dispatch("click", {});
  await page.settle();
  await page.el("read-next").click();
  await page.settle();
  await page.el("read-next").click();
  await page.settle();
  assert.equal(page.el("read-steer-count").text(), "3 of 3");
  assert.equal(page.el("read-next").disabled, false, "Next is not offered on the last block, where it finishes the read");
  await page.el("read-next").click();
  await page.settle();
  assert.deepEqual(page.dismissCalls, [{ messages: [BLOCKED_ID] }], "Next on the last block did not mark the message read");
  assert.match(page.audioStreams.at(-1).url, /ticket-for-1000000000000000002/, "Autoplay did not go on to the next message");
});

test("`#1035 read-next-finish`: the right-arrow key steps the read and finishes it on the last block", async () => {
  const { page, rows } = await blockedRead();
  await rows[0].dispatch("click", {});
  await page.settle();
  await press(page, page.el("scroll-area"), "ArrowRight");
  assert.equal(page.el("read-steer-count").text(), "2 of 3", "ArrowRight did not step the read");
  await press(page, page.el("scroll-area"), "ArrowRight");
  assert.equal(page.el("read-steer-count").text(), "3 of 3");
  await press(page, page.el("scroll-area"), "ArrowRight");
  await page.settle();
  assert.deepEqual(page.dismissCalls, [{ messages: [BLOCKED_ID] }], "ArrowRight on the last block did not finish the read");
  // `#2864 vibe-talk-react-keeps-reading`: the strip stays for React's moment after the read, then goes.
  assert.equal(page.el("read-steer").hidden, false, "the strip went from under the thumb as the arrow finished the read");
  page.expireTimers(sourceConstant("READ_END_REACT_MS"));
  await page.settle();
  assert.equal(page.el("read-steer").hidden, true, "the strip outlived the read the arrow finished");
});

// --- `#2623 vibe-talk-autoplay-back-to-previous-message`: Back rejoins the message read before ----

/** A page with Autoplay running `kept`'s way and three messages of three blocks each, in Read. */
async function trailRead(kept = "1") {
  const page = newPage(new Map([["vibe-talk.voice.autoplay", kept]]));
  page.enableStreamedAudio();
  page.enableAbort();
  const ids = ["1000000000000000001", "1000000000000000002", "1000000000000000003"];
  for (const id of ids) page.speechBlocks[id] = BLOCKED_KINDS;
  await signIn(page);
  const rows = await inReadingMode(page, ids.map((id, at) => message({
    id, author_id: `100000000000000001${at}`,
    content: "The run finished.\n\n- the budget landed\n- the rewrite is a draft",
    content_html: BLOCKED_HTML, timestamp: `2026-08-19T05:3${at}:00.000Z`,
  })));
  return { page, rows, ids };
}

/** The messages streamed so far, in order, consecutive blocks of one read counted once. */
const streamedMessages = (page) => page.audioStreams
  .map((stream) => (/ticket-for-([^/?]+)/.exec(String(stream.url)) || [])[1])
  .filter((id, at, all) => id && (at === 0 || all[at - 1] !== id));

/** Hear the read in progress out, block by block, until Autoplay has gone on. */
async function hearOut(page, fromStream) {
  let at = fromStream;
  for (let block = 0; block < 3; block += 1) {
    const stream = page.audioStreams[at];
    at += 1;
    stream.controller.bytes(joined(wavHeader(1000, 1), pcm(...new Array(100).fill(0x2000))));
    await page.settle();
    stream.controller.drop();
    await page.settle();
  }
  // The scheduled blocks end, as a listener's ear would end them, and the read is heard out.
  for (const source of [...page.audio.sources]) if (source.onended) source.onended();
  await page.settle();
  return at;
}

/** Finish the read in progress from its strip: Next through its blocks, the last finishing it. */
async function finishFromStrip(page) {
  await page.el("read-next").click();
  await page.settle();
  await page.el("read-next").click();
  await page.settle();
  await page.el("read-next").click();
  await page.settle();
}

test("`#2623 vibe-talk-autoplay-back-to-previous-message`: after Autoplay advances, Previous on the first chunk reads the previous message from its last chunk, archiving nothing more", async () => {
  const { page, rows, ids } = await trailRead();
  await rows[0].dispatch("click", {});
  await page.settle();
  // Hear the first message out; Autoplay goes on to the second, at its first chunk.
  await hearOut(page, 0);
  assert.equal(page.el("read-steer-count").text(), "1 of 3", "Autoplay did not go on to the second message");
  assert.deepEqual(page.dismissCalls, [{ messages: [ids[0]] }]);
  // Back: the first message again, from its last chunk, still archived, nothing more archived.
  await page.el("read-prev").click();
  await page.settle();
  assert.equal(page.el("read-steer-count").text(), "3 of 3", "Back did not land on the previous message's last chunk");
  assert.equal(litBlock(page.el("discord-log").children[0]), "li:the rewrite is a draft", "Back did not light the last chunk");
  assert.equal(blockOf(page.audioStreams.at(-1).url), "2", "Back did not read the last chunk");
  assert.deepEqual(page.dismissCalls, [{ messages: [ids[0]] }], "Back archived or marked something read");
  assert.equal(rowState(page, 0).archived, "true", "the message Back returned to was un-archived");
  // Nothing goes on by itself after Back: the read stands where Back put it.
  await page.settle();
  assert.equal(page.el("read-steer-count").text(), "3 of 3", "the read moved on by itself after Back");
});

test("`#2623 vibe-talk-autoplay-back-to-previous-message`: the trail walks back more than one message, newest first", async () => {
  const { page, rows, ids } = await trailRead();
  await rows[0].dispatch("click", {});
  await page.settle();
  // Previous with an empty trail keeps its old meaning: the first chunk starts again.
  await page.el("read-prev").click();
  await page.settle();
  assert.equal(blockOf(page.audioStreams.at(-1).url), "0", "Previous on the first chunk with no trail did not start it again");
  assert.deepEqual(streamedMessages(page), [ids[0]]);
  await finishFromStrip(page);
  assert.deepEqual(streamedMessages(page), [ids[0], ids[1]], "Autoplay did not go on to the second message");
  await finishFromStrip(page);
  assert.deepEqual(streamedMessages(page), [ids[0], ids[1], ids[2]], "Autoplay did not go on to the third message");
  assert.deepEqual(page.dismissCalls.map((call) => call.messages[0]), [ids[0], ids[1]]);
  // Back to the second message's last chunk, then through it to its first, then Back to the first's last.
  await page.el("read-prev").click();
  await page.settle();
  assert.equal(page.el("read-steer-count").text(), "3 of 3", "Back did not land on the second message's last chunk");
  assert.equal(litBlock(page.el("discord-log").children[1]), "li:the rewrite is a draft");
  await page.el("read-prev").click();
  await page.settle();
  await page.el("read-prev").click();
  await page.settle();
  assert.equal(page.el("read-steer-count").text(), "1 of 3");
  await page.el("read-prev").click();
  await page.settle();
  assert.equal(page.el("read-steer-count").text(), "3 of 3", "the second Back did not reach the first message's last chunk");
  assert.equal(litBlock(page.el("discord-log").children[0]), "li:the rewrite is a draft");
  assert.deepEqual(page.dismissCalls.map((call) => call.messages[0]), [ids[0], ids[1]], "the walk back archived something");
});

test("`#2623 vibe-talk-autoplay-back-to-previous-message`: under Fold read the just-finished message stays visible under the hold, and Back lands on its last chunk", async () => {
  const { page, rows, ids } = await trailRead();
  await chooseReadMode(page, "Fold read");
  await rows[0].dispatch("click", {});
  await page.settle();
  await finishFromStrip(page);
  await finishFromStrip(page);
  assert.deepEqual(streamedMessages(page), [ids[0], ids[1], ids[2]]);
  // Liaison 1497 (the flipped assertion is intended): the just-finished message
  // is NOT folded away — it stays drawn and archived under the shared hold,
  // while the earlier finish, its hold released by the newer one, has folded.
  const rowsNow = [...page.el("discord-log").children];
  assert.equal(rowsNow[1].hidden, false, "the just-finished message was folded away after the advance");
  assert.notEqual(rowsNow[1].getAttribute("data-read-run"), "member", "the just-finished message was folded into its run");
  assert.equal(rowState(page, 1).archived, "true", "the held message is not standing archived");
  // Only one row is held: the newest finish holding is the earlier one's release,
  // and a lone released read row folds or stands by the run planner's own rule.
  await page.el("read-prev").click();
  await page.settle();
  const landed = page.el("discord-log").children[1];
  assert.equal(landed.hidden, false, "Back left the message hidden");
  assert.notEqual(landed.getAttribute("data-read-run"), "member", "Back left the message in its folded run");
  assert.equal(page.el("read-steer-count").text(), "3 of 3", "Back did not land on its last chunk");
  assert.equal(litBlock(landed), "li:the rewrite is a draft");
  assert.equal(rowState(page, 1).archived, "true", "Back un-archived the message it returned to");
  assert.deepEqual(page.dismissCalls.map((call) => call.messages[0]), [ids[0], ids[1]], "Back archived something more");
});

test("`#2623 vibe-talk-autoplay-back-to-previous-message`: the device voice goes back too, to the last chunk it spoke", async () => {
  const page = devicePage(undefined, new Map([["vibe-talk.voice.autoplay", "1"]]));
  await signIn(page);
  const first = "First message opens here. " + "It keeps talking through several short sentences as it goes. ".repeat(3) + "First message ends with this tail.";
  const second = "Second message opens here. " + "It also keeps talking for a while in short sentences. ".repeat(3) + "Second message ends with this tail.";
  const rows = await inReadingMode(page, [
    message({ id: "1000000000000000001", author_id: "1000000000000000010", content: first, timestamp: "2026-08-19T05:30:00.000Z" }),
    message({ id: "1000000000000000002", author_id: "1000000000000000011", content: second, timestamp: "2026-08-19T05:40:00.000Z" }),
  ]);
  await rows[0].dispatch("click", {});
  await page.settle();
  for (let at = 0; at < 20 && !String(page.deviceSpeech.utterances.at(-1).text).includes("Second message"); at += 1) {
    page.deviceSpeech.utterances.at(-1).end();
    await page.settle();
  }
  assert.match(String(page.deviceSpeech.utterances.at(-1).text), /Second message/, "Autoplay did not go on with the device voice");
  assert.equal(page.dismissCalls.length, 1, "the first message was not archived as it finished");
  const spoken = page.deviceSpeech.utterances.length;
  await page.el("read-prev").click();
  await page.settle();
  assert.match(String(page.deviceSpeech.utterances.at(-1).text), /First message ends with this tail/,
    "Back did not speak the first message's last chunk");
  assert.equal(page.dismissCalls.length, 1, "Back archived something more");
  assert.equal(page.deviceSpeech.utterances.length, spoken + 1, "something else was read after Back");
});

test("`#3220 vibe-talk-reverse-autoplay`: inside a message nothing reverses — the light and the arrows run forwards, ArrowRight finishes into the older unread, and Back exits to the previous unread", async () => {
  const { page, rows, ids } = await trailRead("reverse");
  await rows[2].dispatch("click", {});
  await page.settle();
  assert.equal(page.el("read-steer-count").text(), "1 of 3");
  // The keys steer the read as they always have, forwards through its chunks.
  await press(page, page.el("scroll-area"), "ArrowRight");
  assert.equal(page.el("read-steer-count").text(), "2 of 3", "ArrowRight did not step forwards inside the message");
  await press(page, page.el("scroll-area"), "ArrowRight");
  assert.equal(page.el("read-steer-count").text(), "3 of 3");
  assert.equal(litBlock(page.el("discord-log").children[2]), "li:the rewrite is a draft",
    "the light did not follow the chunks forwards to the message's end");
  // On the last chunk the same key finishes it (`#1035`), and the sweep goes the way it's set: up to
  // the older unread, which starts at its own first chunk rather than being read backwards.
  await press(page, page.el("scroll-area"), "ArrowRight");
  await page.settle();
  assert.deepEqual(streamedMessages(page), [ids[2], ids[1]], "finishing in reverse did not go on to the older message");
  assert.deepEqual(page.dismissCalls, [{ messages: [ids[2]] }], "the finished message was not marked read");
  assert.equal(page.el("read-steer-count").text(), "1 of 3", "the older message did not start at its first chunk");
  // #3416 reverse-autoplay-unread: reverse Back exits the top to the previous unread, never the archived trail.
  await page.el("read-prev").click();
  await page.settle();
  assert.deepEqual(streamedMessages(page), [ids[2], ids[1], ids[0]], "Back rejoined an archived message");
  assert.equal(page.el("read-steer-count").text(), "1 of 3", "the previous unread didn't start at its top");
  assert.deepEqual(page.dismissCalls, [{ messages: [ids[2]] }], "Back marked something read");
});

test("`#3220 vibe-talk-reverse-autoplay`: under Fold read a reverse advance still leaves the message just finished standing, archived and unfolded", async () => {
  const { page, rows, ids } = await trailRead("reverse");
  await chooseReadMode(page, "Fold read");
  await rows[2].dispatch("click", {});
  await page.settle();
  await finishFromStrip(page);
  assert.deepEqual(streamedMessages(page), [ids[2], ids[1]], "reverse did not go on to the older message");
  const finished = page.el("discord-log").children[2];
  assert.equal(finished.hidden, false, "the message just finished was folded away under the reverse advance");
  assert.notEqual(finished.getAttribute("data-read-run"), "member", "the message just finished was folded into its run");
  assert.equal(rowState(page, 2).archived, "true", "the held message isn't standing archived");
});

// --- `#2624 vibe-talk-nested-chunk-navigator` (was `#627 scrubber-thumb-arrows`, revised `#2266`): the big arrows jump groups, the small ones step chunks -------------

/** A message of two sections under headings: h2, p, p, h2, p. Sections begin at blocks 0 and 3. */
const SECTIONED_HTML = "<h2>Done</h2>\n<p>The run finished.</p>\n<p>The budget landed.</p>\n<h2>Open</h2>\n<p>The rewrite is a draft.</p>\n";
const SECTIONED_KINDS = ["heading", "paragraph", "paragraph", "heading", "paragraph"].map((kind) => ({ kind, spoken: true }));
const SECTIONED_CONTENT = "## Done\n\nThe run finished.\n\nThe budget landed.\n\n## Open\n\nThe rewrite is a draft.";

test("`#3325 vibe-talk-reader-direction`: one chunk keeps Back and Next, and reverse wins over a stale redo", async () => {
  const page = newPage(new Map([["vibe-talk.voice.autoplay", "1"]]));
  await signIn(page);
  const ids = ["1000000000000000011", "1000000000000000012", "1000000000000000013"];
  const rows = await inReadingMode(page, ids.map((id, at) => message({ id, author_id: `100000000000000002${at}`,
    content: `message ${at + 1}`, timestamp: `2026-08-19T05:3${at}:00.000Z` })));
  await rows[1].dispatch("click", {});
  await page.settle();
  assert.ok(page.el("read-steer").hasAttribute("data-react-only"), "the premise isn't a one-chunk read");
  assert.match(CSS_CODE, /#read-steer\[data-react-only\] #read-steer-row > :not\(#read-react\):not\(#read-steer-balance\):not\(#read-prev\):not\(#read-next\)/,
    "a one-chunk controller hides Back or Next");
  assert.doesNotMatch(cssBlock(".read-steer-toggle"), /text-overflow:\s*ellipsis/, "the Auto arrow can be ellipsized away");
  await page.el("read-next").click();
  await page.settle();
  assert.deepEqual(page.dismissCalls.map((call) => call.messages[0]), [ids[1]], "Next didn't mark the one chunk read");
  assert.deepEqual(readAloudMessages(page), [ids[1], ids[2]], "Next didn't move to the next message");
  await page.el("read-prev").click();
  await page.settle();
  assert.equal(readAloudMessages(page).at(-1), ids[1], "Back didn't return from a one-chunk read");

  // A redo left by Back belongs to that walk. Starting elsewhere ends it, so
  // Next at the end follows reverse instead of jumping forward to stale work.
  const reverse = await trailRead("reverse");
  await reverse.rows[2].dispatch("click", {});
  await reverse.page.settle();
  await finishFromStrip(reverse.page);
  assert.deepEqual(streamedMessages(reverse.page), [reverse.ids[2], reverse.ids[1]]);
  await reverse.page.el("read-prev").click();
  await reverse.page.settle();
  await reverse.rows[0].dispatch("click", {});
  await reverse.page.settle();
  await finishFromStrip(reverse.page);
  assert.equal(streamedMessages(reverse.page).at(-1), reverse.ids[0],
    "reverse reverted to a stale forward redo");
});

test("`#3327 vibe-talk-autoplay-skips-owner`: own unread is marked and skipped both ways, unknowns still read", async () => {
  const sweep = async (mode, start) => {
    const page = newPage(new Map([["vibe-talk.voice.autoplay", mode]]));
    page.ownerAuthorIds = ["U0OWNER"];
    const ids = [1,2,3,4].map((n) => `100000000000000003${n}`);
    page.ownDecided.add(ids[1]);
    await signIn(page);
    const authors = [{author_id:"1000000000000000041"}, {author:"owner",author_id:"U0OWNER",author_is_bot:false},
      {author:"mystery",author_id:"1000000000000000043",author_is_bot:false}, {author_id:"1000000000000000044"}];
    const rows = await inReadingMode(page, ids.map((id, at) => message({ id, ...authors[at],
      content:`message ${at+1}`, timestamp:`2026-08-19T05:3${at}:00.000Z` })));
    await rows[start].dispatch("click", {}); await page.settle();
    await page.players.at(-1).end(); await page.settle();
    return {page, ids};
  };
  const forward = await sweep("1", 0);
  assert.deepEqual(readAloudMessages(forward.page), [forward.ids[0], forward.ids[2]], "forward read the owner or skipped the unknown");
  assert.ok(forward.page.dismissCalls.some((c) => c.messages.includes(forward.ids[1])), "own unread wasn't marked read");
  const reverse = await sweep("reverse", 3);
  assert.deepEqual(readAloudMessages(reverse.page), [reverse.ids[3], reverse.ids[2]]);
  await reverse.page.players.at(-1).end(); await reverse.page.settle();
  assert.deepEqual(readAloudMessages(reverse.page), [reverse.ids[3], reverse.ids[2], reverse.ids[0]], "reverse read the owner");

  const page = newPage(new Map([["vibe-talk.voice.autoplay", "1"]]));
  page.ownerAuthorIds = ["U0OWNER"];
  const ids = [1,2,3].map((n) => `100000000000000005${n}`);
  page.ownDecided.add(ids[0]); page.ownDecided.add(ids[2]);
  await signIn(page);
  const rows = await inReadingMode(page, ids.map((id, at) => message({ id,
    ...(at === 1 ? {author_id:"1000000000000000061"} : {author:"owner",author_id:"U0OWNER",author_is_bot:false}),
    content:`message ${at+1}`, timestamp:`2026-08-19T05:3${at}:00.000Z` })));
  await rows[1].dispatch("click", {}); await page.settle();
  await page.players.at(-1).end(); await page.settle();
  assert.deepEqual(readAloudMessages(page), [ids[1]]);
  assert.equal(page.el("autoplay-turn").hidden, true, "the banner offered the owner's own messages");
  assert.ok([ids[0],ids[2]].every((id) => page.dismissCalls.some((c) => c.messages.includes(id))));
});

test("`#2624 vibe-talk-nested-chunk-navigator`: four arrows, each a 44px target with its own name, the fat pair jumping groups and the thin pair stepping chunks", () => {
  for (const [id, label, weight] of [["read-section-prev", "Previous group", "fat"], ["read-section-next", "Next group", "fat"],
    ["read-prev", "Previous chunk", "thin"], ["read-next", "Next chunk", "thin"]]) {
    const tag = HTML_CODE.match(new RegExp(`<button id="${id}"[^>]*>`))[0];
    assert.match(tag, new RegExp(`aria-label="${label}"`), `${id} is not named ${label}`);
    assert.match(tag, new RegExp(`data-weight="${weight}"`), `${id} is not a ${weight} arrow`);
    assert.match(tag, /class="read-steer-button read-steer-arrow"/, `${id} is not drawn as an arrow`);
  }
  assert.match(cssBlock(".read-steer-arrow"), /min-width:\s*2\.75rem/, "an arrow's target is narrower than 44px");
  assert.match(cssBlock(".read-steer-button"), /min-height:\s*2\.75rem/, "an arrow's target is shorter than 44px");
  // `#828 voice-page-read-nav-center` (once at a phone's right edge): the row centres the group, never spread to
  // both edges, and keeps it to one line.
  const phone = cssRules(CSS_CODE, ":root[data-read-strip] #read-steer").join("\n");
  assert.doesNotMatch(phone, /justify-content:\s*flex-end/, "on a phone the arrows still stand at the right edge");
  const row = cssBlock("#read-steer-row");
  assert.match(row, /justify-content:\s*center/, "the arrows' row does not centre its group");
  assert.match(row, /flex-wrap:\s*nowrap/, "the arrows' row can wrap");
  assert.doesNotMatch(phone + row, /space-between/, "on a phone the arrows are still spread to the two edges");
});

test("`#2624 vibe-talk-nested-chunk-navigator`: the big arrows jump to the first chunk of the next or previous group; the small ones step chunks across borders", async () => {
  const { page, rows } = await blockedRead({ html: SECTIONED_HTML, kinds: SECTIONED_KINDS, content: SECTIONED_CONTENT });
  await rows[0].dispatch("click", {});
  await page.settle();
  assert.equal(page.el("read-steer-count").text(), "1 of 5");
  // Nested visual: two outlined groups holding 3 and 2 boxed chunks.
  const wraps = page.el("read-timeline").descendants().filter((node) => node.className === "read-timeline-group");
  assert.deepEqual(wraps.map((wrap) => wrap.children.length), [3, 2], "the timeline does not nest 3 + 2 chunks in two groups");
  assert.equal(page.el("read-section-prev").disabled, true, "Previous group is offered in the first group");
  assert.equal(page.el("read-section-next").disabled, false, "Next group is not offered before the second heading");
  await page.el("read-section-next").click();
  await page.settle();
  assert.equal(page.el("read-steer-count").text(), "4 of 5", "Next group did not land on the second heading");
  assert.equal(blockOf(page.audioStreams.at(-1).url), "3");
  assert.equal(page.el("read-section-next").disabled, true, "Next group is offered in the last group");
  const before = page.audioStreams.length;
  await page.el("read-section-next").click();
  await page.settle();
  assert.equal(page.audioStreams.length, before, "Next group in the last group asked for something");
  // The small arrows cross the border both ways, one chunk a press.
  await page.el("read-prev").click();
  await page.settle();
  assert.equal(page.el("read-steer-count").text(), "3 of 5", "the small Previous did not cross into the previous group");
  await page.el("read-next").click();
  await page.settle();
  assert.equal(page.el("read-steer-count").text(), "4 of 5", "the small Next did not cross into the next group");
  // Big Previous from a group's first chunk: the previous group's first.
  await page.el("read-section-prev").click();
  await page.settle();
  assert.equal(page.el("read-steer-count").text(), "1 of 5", "Previous group from the second heading did not go to the first");
  await page.el("read-next").click();
  await page.settle();
  await page.el("read-next").click();
  await page.settle();
  assert.equal(page.el("read-steer-count").text(), "3 of 5", "the small Next did not step one chunk");
  // Big Previous inside the FIRST group asks for nothing (never the current
  // group's start, the `#627` rule as revised by `#2266` this replaces).
  assert.equal(page.el("read-section-prev").disabled, true, "Previous group is offered inside the first group");
  const inside = page.audioStreams.length;
  await page.el("read-section-prev").click();
  await page.settle();
  assert.equal(page.audioStreams.length, inside, "Previous group inside the first group asked for something");
  assert.equal(page.el("read-steer-count").text(), "3 of 5", "Previous group inside the first group moved the read");
});

test("`#2624 vibe-talk-nested-chunk-navigator`: with no headings a group is a block whole, a list of items one group", async () => {
  // The three-block fixture: a paragraph, then a list of two items. Its groups: the paragraph, the list.
  const { page, rows } = await blockedRead();
  await rows[0].dispatch("click", {});
  await page.settle();
  await page.el("read-section-next").click();
  await page.settle();
  assert.equal(page.el("read-steer-count").text(), "2 of 3", "Next group did not go to the list");
  assert.equal(page.el("read-section-next").disabled, true, "the list's second item was taken for a group of its own");
  await page.el("read-next").click();
  await page.settle();
  assert.equal(page.el("read-steer-count").text(), "3 of 3");
  // Big Previous from inside the list: the previous group's first chunk,
  // not the list's own start (the replaced `#627`/`#2266` landing).
  await page.el("read-section-prev").click();
  await page.settle();
  assert.equal(page.el("read-steer-count").text(), "1 of 3", "Previous group inside the list did not go to the paragraph");
});

test("`#2624 vibe-talk-nested-chunk-navigator`: a paragraph's pieces are one group, and the media keys still step one chunk", async () => {
  // A long paragraph read in two pieces, then a paragraph: groups at 0 and 2.
  const kinds = [{ kind: "paragraph", spoken: true, element: 0, piece: 0, pieces: 2 },
    { kind: "paragraph", spoken: true, element: 0, piece: 1, pieces: 2 }, { kind: "paragraph", spoken: true, element: 1 }];
  const { page, rows } = await blockedRead({ mediaSession: true, kinds,
    html: "<p>The run finished. The budget landed.</p>\n<p>The rewrite is a draft.</p>\n",
    content: "The run finished. The budget landed.\n\nThe rewrite is a draft." });
  await rows[0].dispatch("click", {});
  await page.settle();
  await page.el("read-section-next").click();
  await page.settle();
  assert.equal(page.el("read-steer-count").text(), "3 of 3", "Next group stopped at a paragraph's second piece");
  page.mediaSession.handlers.previoustrack();
  await page.settle();
  assert.equal(page.el("read-steer-count").text(), "2 of 3", "the media key's previous did not step one chunk");
  // Chunk 2 is the first group's second piece: big Previous is disabled there.
  assert.equal(page.el("read-section-prev").disabled, true, "Previous group is offered inside the first group");
  await page.el("read-next").click();
  await page.settle();
  assert.equal(page.el("read-steer-count").text(), "3 of 3");
  // Big Previous from the second group lands on chunk 1, the first chunk
  // of the previous group.
  await page.el("read-section-prev").click();
  await page.settle();
  assert.equal(page.el("read-steer-count").text(), "1 of 3", "Previous group did not land on the first group's first chunk");
});

test("`#2624 vibe-talk-nested-chunk-navigator`: a one-group message disables both big arrows and the small ones still step", async () => {
  // One paragraph in two pieces: two small chunks, one big group.
  const kinds = [{ kind: "paragraph", spoken: true, element: 0, piece: 0, pieces: 2 },
    { kind: "paragraph", spoken: true, element: 0, piece: 1, pieces: 2 }];
  const { page, rows } = await blockedRead({ kinds,
    html: "<p>The run finished. The budget landed.</p>\n",
    content: "The run finished. The budget landed." });
  await rows[0].dispatch("click", {});
  await page.settle();
  assert.equal(page.el("read-steer-count").text(), "1 of 2");
  const wraps = page.el("read-timeline").descendants().filter((node) => node.className === "read-timeline-group");
  assert.deepEqual(wraps.map((wrap) => wrap.children.length), [2], "a one-group read does not show one outlined group of two chunks");
  assert.equal(page.el("read-section-prev").disabled, true, "Previous group is offered in a one-group read");
  assert.equal(page.el("read-section-next").disabled, true, "Next group is offered in a one-group read");
  const before = page.audioStreams.length;
  await page.el("read-section-next").click();
  await page.settle();
  assert.equal(page.audioStreams.length, before, "Next group in a one-group read asked for something");
  await page.el("read-next").click();
  await page.settle();
  assert.equal(page.el("read-steer-count").text(), "2 of 2", "the small Next did not step within the one group");
});

test("THE MEDIA KEYS move the read: previoustrack, nexttrack, pause and play, kept by a silent element", async () => {
  // A steering wheel's or a headset's buttons reach a page only while it plays a media element,
  // and Web Audio is not one: the page plays silence alongside the read to hold them.
  const { page, rows } = await blockedRead({ mediaSession: true });
  await rows[0].dispatch("click", {});
  await page.settle();
  const session = page.mediaSession;
  assert.deepEqual(Object.keys(session.handlers).sort(), ["nexttrack", "pause", "play", "previoustrack", "stop"]);
  assert.equal(session.playbackState, "playing");
  const keeper = page.players.find((player) => /^blob:/.test(player.url));
  assert.ok(keeper && keeper.playCount >= 1 && keeper.loop === true, "no silent element holds the media keys");

  session.handlers.nexttrack();
  await page.settle();
  assert.equal(page.el("read-steer-count").text(), "2 of 3");
  session.handlers.previoustrack();
  await page.settle();
  assert.equal(page.el("read-steer-count").text(), "1 of 3");

  page.audio.state = "running";
  page.audio.suspend = async () => { page.audio.state = "suspended"; };
  session.handlers.pause();
  await page.settle();
  assert.equal(page.audio.state, "suspended", "pause did not stop the audio clock");
  assert.equal(session.playbackState, "paused");
  assert.equal(keeper.paused, true, "the silent element played on through a pause");
  assert.equal(page.el("read-steer-count").text(), "1 of 3", "pausing moved the read");
  session.handlers.play();
  await page.settle();
  assert.equal(page.audio.state, "running", "play did not start the audio clock again");
  assert.equal(session.playbackState, "playing");

  // A media key's jump keeps the read's keys and its silence: nothing in between let them go.
  const statesBefore = session.states.length;
  session.handlers.nexttrack();
  await page.settle();
  assert.ok(!session.states.slice(statesBefore).includes("none"), `a jump let the media keys go: ${session.states}`);

  // When the read stops, the keys, the title and the silence go with it. The media stop is the
  // way used here: the Read button is Pause while a read plays (`#434 read-aloud-pause`).
  session.handlers.stop();
  await page.settle();
  assert.equal(session.playbackState, "none");
  assert.equal(keeper.paused, true);
  assert.equal(session.handlers.nexttrack, null, "the page kept the media keys after the read");
  assert.equal(session.metadata, null);
});

test("...and on a browser without Web Audio, pause and play pause and play the element reading", async () => {
  const page = newPage();
  page.enableMediaSession();
  page.speechBlocks[BLOCKED_ID] = BLOCKED_KINDS;
  await signIn(page);
  const rows = await inReadingMode(page, [message({ id: BLOCKED_ID,
    content: "The run finished.\n\n- the budget landed\n- the rewrite is a draft", content_html: BLOCKED_HTML })]);
  await rows[0].dispatch("click", {});
  await page.settle();
  const reading = page.players.find((player) => /block=0/.test(player.url));
  assert.ok(reading, "the first block was not handed to an <audio>");
  page.mediaSession.handlers.pause();
  await page.settle();
  assert.equal(reading.paused, true, "pause left the element playing");
  const plays = reading.playCount;
  page.mediaSession.handlers.play();
  await page.settle();
  assert.equal(reading.playCount, plays + 1, "play did not play the element again");
});

test("`#434 read-aloud-pause`: THE READ BUTTON AND THE MEDIA KEYS ARE ONE STATE, AND THE STRIP HAS NO PAUSE OF ITS OWN", async () => {
  // The owner: play/pause never reached the Read button. One state path, said two ways: the Read
  // button and the media session. `#537 scrub-bar-no-play-pause`: the strip's own Pause is gone.
  const { page, rows } = await blockedRead({ mediaSession: true });
  await rows[0].dispatch("click", {});
  await page.settle();
  assert.equal(page.el("read-aloud-label").text(), "Pause", "the Read button does not say Pause while a read plays");
  assert.equal(page.el("read-steer-count").text(), "1 of 3");

  // Pause from the Read button: the clock stops, the position stays, every control agrees.
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(page.audio.state, "suspended", "the Read button's Pause did not stop the audio clock");
  assert.equal(page.el("read-steer-count").text(), "1 of 3", "pausing moved the read");
  assert.equal(page.el("read-aloud-label").text(), "Resume", "the Read button does not say Resume while paused");
  assert.equal(page.mediaSession.playbackState, "paused", "the media session was not told of the pause");

  // Resume from the Read button: the same state.
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(page.audio.state, "running", "the Read button's Resume did not start the clock again");
  assert.equal(page.el("read-aloud-label").text(), "Pause");
  assert.equal(page.el("read-aloud-label").text(), "Pause");
  assert.equal(page.mediaSession.playbackState, "playing");

  // Pause from a media key, resume from the Read button: still the one state.
  page.mediaSession.handlers.pause();
  await page.settle();
  assert.equal(page.el("read-aloud-label").text(), "Resume", "a media-key pause left the Read button saying Pause");
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(page.audio.state, "running", "the Read button did not resume a media-key pause");
  assert.equal(page.mediaSession.playbackState, "playing");

  // A jump made while held cues the next block up HELD: Next is not a Play nobody pressed.
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(page.audio.state, "suspended");
  await page.el("read-next").click();
  await page.settle();
  assert.equal(page.el("read-steer-count").text(), "2 of 3", "Next while held did not cue the next block");
  assert.equal(page.audio.state, "suspended", "Next while held started the audio clock");
  assert.equal(page.el("read-aloud-label").text(), "Resume", "the cued block is not held");
  assert.equal(page.mediaSession.playbackState, "paused");
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(page.audio.state, "running", "Play did not start the cued block");

  // Stopped, the Read button is the way out again and the strip is gone.
  page.mediaSession.handlers.stop();
  await page.settle();
  assert.equal(page.el("read-steer").hidden, true, "the strip outlived the read");
  assert.equal(page.el("read-aloud-label").text(), "Stop", "with nothing playing the Read button is not the way out");
});

test("`#434 read-aloud-pause`: a resume after the speech ticket ended re-prepares and reads the paused block again", async () => {
  // A pause can outlive the ten-minute ticket (#368 speech-ticket-gone territory): resuming on the
  // dead URL would fail the read part-way through. It prepares again and restarts the paused block.
  const { page, rows } = await blockedRead({ mediaSession: true });
  await rows[0].dispatch("click", {});
  await page.settle();
  await page.el("read-next").click();
  await page.settle();
  assert.equal(page.el("read-steer-count").text(), "2 of 3", "the premise: the read is not on its second block");
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(page.audio.state, "suspended", "the premise: the read is not paused");
  const before = page.prepareCalls.length;
  const streams = page.audioStreams.length;
  page.speechTicketSuffix = "-again";
  page.setClock(page.clock() + page.speechTicketTtlSeconds * 1000 + 1_000);
  await page.el("read-aloud").click();
  await page.settle();
  const again = page.prepareCalls.slice(before).filter((call) => (call.ids || []).includes(BLOCKED_ID)).length;
  assert.ok(again >= 1, "the resume on an ended ticket prepared nothing again");
  assert.ok(page.audioStreams.length > streams, "the resume asked for no audio again");
  const resumed = page.audioStreams.at(-1);
  assert.match(resumed.url, /-again\?/, `the resume played the URL whose ticket had ended: ${resumed.url}`);
  assert.equal(blockOf(resumed.url), "1", "the resume did not restart the paused block");
  assert.equal(page.el("read-steer-count").text(), "2 of 3", "the resume moved the read off the paused block");
  assert.equal(page.audio.state, "running", "the resumed read is not playing");
  assert.equal(page.el("read-aloud-label").text(), "Pause");
});

test("`#2625 vibe-talk-read-aloud-block0-asked-twice`: a held resume names itself a resume, and Previous at the first block still restarts it as a gesture", async () => {
  const { page, rows } = await blockedRead({ mediaSession: true });
  await rows[0].dispatch("click", {});
  await page.settle();
  const first = page.audioStreams.at(-1);
  assert.equal(blockOf(first.url), "0");
  assert.equal(reasonOf(first.url), "tap", "the tap's own ask does not name itself");

  // Previous at the first block: an explicit gesture, restarting the block from its top,
  // exactly as before — uncapped, and named a jump.
  page.mediaSession.handlers.previoustrack();
  await page.settle();
  const restarted = page.audioStreams.at(-1);
  assert.notEqual(restarted, first, "Previous at the first block asked for nothing");
  assert.equal(blockOf(restarted.url), "0", "Previous at the first block did not restart it");
  assert.equal(reasonOf(restarted.url), "jump", "the Previous restart does not name itself a gesture");

  // Held, its ticket ended, resumed: the paused block is asked for again (its audio is
  // gone) — and the ask names itself a resume, not a fresh tap.
  await page.el("read-next").click();
  await page.settle();
  assert.equal(page.el("read-steer-count").text(), "2 of 3");
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(page.audio.state, "suspended", "the premise: the read is not paused");
  page.speechTicketSuffix = "-again";
  page.setClock(page.clock() + page.speechTicketTtlSeconds * 1000 + 1_000);
  const streams = page.audioStreams.length;
  await page.el("read-aloud").click();
  await page.settle();
  assert.ok(page.audioStreams.length > streams, "the held resume asked for no audio");
  const resumed = page.audioStreams.at(-1);
  assert.equal(blockOf(resumed.url), "1", "the held resume did not resume the paused block");
  assert.equal(reasonOf(resumed.url), "resume", "the held resume's ask does not name itself");
});

test("`#2625 vibe-talk-read-aloud-block0-asked-twice`: a read carried over a view switch resumes from what was heard, and machinery alone cannot ask one block forever", async () => {
  const { page, rows } = await blockedRead({ mediaSession: true });
  await rows[0].dispatch("click", {});
  await page.settle();
  const askedFor = (block) => page.audioStreams.filter((stream) => blockOf(stream.url) === block).length;
  assert.equal(askedFor("0"), 1, "the premise: the tap did not ask for the first block once");

  // Carried over a switch with its first block heard whole: that block is NOT asked for
  // again; the carried read starts at the next one and names the switch as its reason.
  const carried = page.pure(`(() => {
    const owner = readAloudOwner();
    const snapshot = owner.readerSnapshot();
    snapshot.heardDone = true;
    return owner.resumeReader(snapshot);
  })()`);
  assert.equal(carried, true, "the carried read was not resumed");
  await page.settle();
  assert.equal(askedFor("0"), 1, "a block heard whole was asked for again after the switch");
  const next = page.audioStreams.at(-1);
  assert.equal(blockOf(next.url), "1", "the carried read did not carry on at the next block");
  assert.equal(reasonOf(next.url), "view-switch", "the carried read's ask does not name the switch");

  // Carried again and again with nothing heard (no gesture in between): the first block
  // is asked for at most READ_REASK_LIMIT times by machinery, then skipped — never the
  // eight asks of the live log.
  const again = async () => {
    page.pure(`(() => {
      const owner = readAloudOwner();
      const snapshot = owner.readerSnapshot();
      snapshot.part = 0;
      snapshot.block = 0;
      snapshot.heardDone = false;
      snapshot.heardMs = 0;
      return owner.resumeReader(snapshot);
    })()`);
    await page.settle();
  };
  await again();
  await again();
  await again();
  await again();
  assert.ok(askedFor("0") <= 4, `machinery asked for the first block ${askedFor("0")} times on one ticket`);
});

test("`#434 read-aloud-pause`: the device voice stops at the sentence on Pause and says it again on Resume, from the Read button", async () => {
  // `#554 read-pause-reply-resume`: never the engine's own pause, which Chrome on Android does not have
  // (its pause stops the voice and its resume does nothing, so a resume that asked the engine was silent).
  const page = devicePage();
  await signIn(page);
  const rows = await inReadingMode(page, [message({ id: "1000000000000000001", content: "One short message." })]);
  await rows[0].dispatch("click", {});
  await page.settle();
  assert.equal(page.deviceSpeech.utterances.length, 1, "the premise: nothing is being said");
  assert.equal(page.el("read-aloud-label").text(), "Pause");
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(page.deviceSpeech.pauses, 0, "Pause asked the engine for a pause Chrome on Android does not have");
  assert.equal(page.deviceSpeech.cancellations, 1, "Pause did not stop the device voice");
  assert.equal(page.el("read-aloud-label").text(), "Resume");
  // The cancelled utterance's late events are not the read ending or failing.
  page.deviceSpeech.utterances[0].fail("interrupted");
  page.deviceSpeech.utterances[0].end();
  await page.settle();
  assert.equal(page.el("read-aloud-label").text(), "Resume", "the stopped utterance's events ended the held read");
  assert.deepEqual(page.dismissCalls, [], "a paused read was archived as heard");
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(page.deviceSpeech.utterances.length, 2, "Resume said nothing");
  assert.equal(page.deviceSpeech.utterances[1].text, "One short message.", "Resume did not say the paused sentence again");
  assert.equal(page.el("read-aloud-label").text(), "Pause");
  page.deviceSpeech.utterances[1].end();
  await page.settle();
  assert.deepEqual(page.dismissCalls, [{ messages: ["1000000000000000001"] }], "the resumed read did not finish as heard");
});

test("`#554 read-pause-reply-resume`: the device voice says one sentence at a time and resumes at the sentence it was paused in", async () => {
  const page = devicePage();
  await signIn(page);
  const sentences = [
    "Before we cut the release, is the migration finished?",
    // A sentence closed inside curly quotes ends there too.
    "Whether the dashboards picked up the \u201cnew partitions.\u201d",
    "Ok then.",
    "And the alert we silenced on Friday should be back on.",
  ];
  const rows = await inReadingMode(page, [message({ id: "1000000000000000001", content: sentences.join(" ") })]);
  await rows[0].dispatch("click", {});
  await page.settle();
  const said = () => page.deviceSpeech.utterances.map((one) => one.text);
  assert.deepEqual(said(), [sentences[0]], "the first utterance is not the first sentence alone");
  page.deviceSpeech.utterances[0].end();
  await page.settle();
  // A sentence too short to stand alone is said with the next.
  assert.deepEqual(said(), [sentences[0], sentences[1]]);
  await page.el("read-aloud").click();
  await page.settle();
  // The reader is away for as long as a reply takes: no watchdog gives the held read up meanwhile.
  page.expireTimers(sourceConstant("BROWSER_SPEECH_FINISH_MS"));
  await page.settle();
  assert.equal(page.el("error").textContent, "", "the held read timed out");
  assert.equal(page.el("read-aloud-label").text(), "Resume");
  await page.el("read-aloud").click();
  await page.settle();
  assert.deepEqual(said(), [sentences[0], sentences[1], sentences[1]], "Resume did not start the paused sentence again");
  page.deviceSpeech.utterances[2].end();
  await page.settle();
  assert.equal(said().at(-1), `${sentences[2]} ${sentences[3]}`);
  page.deviceSpeech.utterances.at(-1).end();
  await page.settle();
  assert.deepEqual(page.dismissCalls, [{ messages: ["1000000000000000001"] }], "the resumed read did not finish as heard");
});

test("`#434 read-aloud-pause`: stopping a held device-voice read leaves the engine unpaused for the next", async () => {
  // An engine cancelled while paused can stay paused, and the next read would speak into that
  // paused queue and die on its start watchdog. `#554 read-pause-reply-resume`: a held read no
  // longer pauses the engine at all, so the engine is left paused here as something else left it.
  const page = devicePage();
  await signIn(page);
  const rows = await inReadingMode(page, [
    message({ id: "1000000000000000001", content: "First held message.", timestamp: "2026-08-19T14:00:00Z" }),
    message({ id: "1000000000000000002", author_id: "1000000000000000012", content: "Second message.", timestamp: "2026-08-19T14:01:00Z" }),
  ]);
  await rows[0].dispatch("click", {});
  await page.settle();
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(page.deviceSpeech.paused, false, "Pause held the engine, which Chrome on Android cannot resume");
  page.deviceSpeech.paused = true;
  await page.el("discord-log").children[0].dispatch("click", {});
  await page.settle();
  assert.equal(page.deviceSpeech.paused, false, "stopping the held read left the engine paused");
  const spoken = page.deviceSpeech.utterances.length;
  await page.el("discord-log").children[1].dispatch("click", {});
  await page.settle();
  assert.equal(page.deviceSpeech.utterances.length, spoken + 1, "the next read never reached the engine");
  assert.equal(page.deviceSpeech.paused, false, "the next read is speaking into a paused engine");
});

test("`#433 read-strip-low`: the strip hugs the chips' measured height and the pill stacks over it", () => {
  // The gap was a fixed 2.6rem kept for the status pill even while it was hidden. The strip now
  // stands on the chips' own measured height, and what floats higher keeps room for the strip.
  const strip = cssBlock("#read-steer");
  assert.match(strip, /bottom:\s*calc\(var\(--chips-foot, 0\.5rem\) \+ var\(--scroll-tools-height, 0px\) \+ var\(--channel-pane-bottom, 0px\)\);/,
    "the strip does not stand on the chips' measured top edge");
  assert.doesNotMatch(strip, /2\.6rem/, "the fixed gap over the chips is still reserved");
  assert.match(cssBlock("#status-line"), /bottom:[^;]*--read-steer-clearance/,
    "the status pill does not stack over the strip and would cover it");
  const own = cssRules(CSS_CODE, "#channel-composer").find((rule) => /margin-top:/.test(rule));
  assert.match(own, /margin-top:[^;]*--read-steer-clearance/,
    "the list's foot keeps no room for the strip, so its last message cannot scroll clear of it");
  assert.match(PAGE_CODE, /"--scroll-tools-height"/, "nothing writes the chips' measured height");
  assert.match(PAGE_CODE, /"--read-steer-clearance"[\s\S]*?\.observe\(el\("read-steer"\)\)/,
    "nothing measures the strip for the room kept over it");
});

test("`#442 read-strip-order`: the strip reads its arrows and k of n in the markup as on screen, and holds no Pause or Stop (`#537`)", () => {
  // In the markup, not by `order`, so Tab and a screen reader meet the controls as they are seen. The
  // desk's grip comes first, at the strip's left. `#537 scrub-bar-no-play-pause`, the owner: "let's
  // remove the pause/play from the floating scrub bar. I like how we currently have stop and pause on
  // the lower bar. We don't need to redundantly have it. We can just have the next and previous".
  const strip = HTML_CODE.slice(HTML_CODE.indexOf('id="read-steer"'), HTML_CODE.indexOf('id="read-timeline"'));
  const ids = [...strip.matchAll(/\bid="(read-[\w-]+)"/g)].map((match) => match[1]);
  // `#627 scrubber-thumb-arrows`, renamed by `#2624`: the fat Previous and Next group, the count, the thin Previous and Next chunk.
  // `#819 voice-page-quoted-reply-and-draft-chip`: and Quote reply, a line of its own over the blocks.
  // `#821 voice-page-read-aloud-react`: React, at the right of the arrows' row, before it. `#828
  // voice-page-read-nav-center`: the row a box of its own, opening on the balance that holds the grip.
  // `#886 voice-page-autoplay`: and Autoplay in the balance at the row's left, after the grip.
  // `#3400 document-bookmarks`: the bookmark right after it in that same balance, because a document
  // read has nothing for Autoplay to sweep and the reader swaps the two in the one slot.
  assert.deepEqual(ids, ["read-steer", "read-steer-row", "read-steer-balance", "read-steer-grip", "read-autoplay", "read-bookmark",
    "read-section-prev", "read-section-next", "read-steer-count", "read-prev", "read-next", "read-react", "read-steer-quote"],
    "the strip's controls are not the grip, Autoplay and its bookmark alternate, the section arrows, the count, the block arrows, React and Quote reply alone");
  assert.ok(!PAGE_ELEMENTS.has("read-pause") && !PAGE_ELEMENTS.has("read-stop"), "the strip still has a Pause or a Stop of its own");
  // The bar under the list keeps both: Read (the Pause of a read playing) and Stop beside it.
  assert.ok(PAGE_ELEMENTS.has("read-aloud") && PAGE_ELEMENTS.has("read-aloud-stop"), "the bar lost its Pause or its Stop");
  for (const selector of ["#read-steer", ".read-steer-button", ".read-steer-arrow", "#read-steer-grip", "#read-autoplay",
    "#read-bookmark", "#read-section-prev", "#read-section-next", "#read-prev", "#read-steer-count", "#read-next"]) {
    for (const rule of cssRules(CSS_CODE, selector)) {
      assert.doesNotMatch(rule, /(^|[\s;])order:|row-reverse|direction:\s*rtl/,
        `${selector} moves the strip's controls on screen away from their order in the markup`);
    }
  }
});

/**
 * `#828 voice-page-read-nav-center`. A read of one block playing: its strip is up for React alone, which
 * can be pressed, with no arrows or count to steer by.
 */
function assertReactAlone(page, why) {
  assert.equal(page.el("read-steer").hidden, false, `${why}: a one-block read draws no strip for React`);
  assert.ok(page.el("read-steer").hasAttribute("data-react-only"), `${why}: a one-block read's strip draws its arrows`);
  assert.equal(page.el("read-react").hidden, false, `${why}: a one-block read offers no React`);
  assert.equal(page.el("read-react").disabled, false, `${why}: React cannot be pressed while the read plays`);
}

/** Reading mode is off: the Read button says Read and is not the way-out colour, nothing plays. */
function assertReadingModeLeft(page, why) {
  assert.equal(page.el("read-aloud-label").text(), "Read", `${why}: the Read button does not say Read`);
  assert.equal(page.el("read-aloud").getAttribute("data-active"), "false", `${why}: reading mode is still on`);
  assert.equal(page.el("read-steer").hidden, true, `${why}: the strip outlived the read`);
  assert.equal(page.el("read-aloud-stop").hidden, true, `${why}: the bar's Stop outlived the read`);
}

test("`#442 read-strip-order`: the bar's Stop ends the read and leaves reading mode in one tap", async () => {
  // The owner: once Read became Pause (`#434`) there was "no way then to STOP or exit read mode".
  // `#537 scrub-bar-no-play-pause`: the bar's Stop is the one; the strip has none.
  const { page, rows } = await blockedRead({ mediaSession: true });
  await rows[0].dispatch("click", {});
  await page.settle();
  assert.equal(page.el("read-steer").hidden, false, "the premise: the strip is up");
  page.el("read-aloud-stop").focus();
  await page.el("read-aloud-stop").click();
  await page.settle();
  assertReadingModeLeft(page, "the bar's Stop");
  assert.equal(page.document.activeElement, page.el("read-aloud"), "the focus went with the Stop that vanished");
  assert.equal(page.mediaSession.playbackState, "none", "the media session still holds a stopped read");

  // Held, too: Stop is not a Play, and a paused read stops the same way.
  // (`#2003`: the Read press itself restarts the first row; no tap follows.)
  await page.el("read-aloud").click();
  await page.settle();
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(page.el("read-aloud-label").text(), "Resume", "the premise: the read is held");
  await page.el("read-aloud-stop").click();
  await page.settle();
  assertReadingModeLeft(page, "the bar's Stop on a held read");
});

test("`#442 read-strip-order`: Read is Pause with Stop beside it while a read plays, and only then", async () => {
  const { page, rows } = await blockedRead();
  assert.equal(page.el("read-aloud-stop").hidden, true, "Stop stands in the bar with reading mode on and nothing playing");
  assert.equal(page.el("read-aloud-label").text(), "Stop", "the premise: with nothing playing Read is the way out");
  await rows[0].dispatch("click", {});
  await page.settle();
  assert.equal(page.el("read-aloud-label").text(), "Pause");
  assert.equal(page.el("read-aloud-stop").hidden, false, "a read plays and the bar has no Stop beside its Pause");
  // `#3400 document-bookmarks`: only a document read gives Auto's slot to the bookmark. A message
  // read is what autoplay sweeps, so its strip keeps Auto standing and the bookmark hidden.
  assert.equal(page.el("read-steer").hidden, false, "the premise: a message read's strip is up");
  assert.equal(page.el("read-autoplay").hidden, false, "a message read playing lost its Auto to the document bookmark");
  assert.equal(page.el("read-bookmark").hidden, true, "the document bookmark stands in a message read's strip");
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(page.el("read-aloud-label").text(), "Resume");
  assert.equal(page.el("read-aloud-stop").hidden, false, "a held read lost the bar's Stop");
  assert.equal(page.el("read-autoplay").hidden, false, "holding a message read took its Auto away");
  assert.equal(page.el("read-bookmark").hidden, true, "holding a message read offered the document bookmark");
  await page.el("read-aloud-stop").click();
  await page.settle();
  assertReadingModeLeft(page, "the bar's Stop");

  // A message of one block has no arrows (`#828`: its strip holds React alone); the bar's Stop is its one-tap way out.
  await page.el("read-aloud").click();
  await page.settle();
  await rows[1].dispatch("click", {});
  await page.settle();
  assertReactAlone(page, "the premise");
  assert.equal(page.el("read-aloud-stop").hidden, false, "a one-block read has no Stop in the bar");
  await page.el("read-aloud-stop").click();
  await page.settle();
  assertReadingModeLeft(page, "the bar's Stop on a one-block read");
});

test("`#442 read-strip-order`: a jump that waits for its block keeps Pause and Stop where they were", async () => {
  // A ticket near its end makes a jump prepare again before the next block plays, and for that
  // wait nothing is playing. The bar must not fold Stop away and turn Read into a Stop under the
  // thumb meanwhile: a tap meant to pause would leave reading mode.
  const page = newPage();
  page.enableStreamedAudio();
  page.speechBlocks[BLOCKED_ID] = BLOCKED_KINDS;
  page.speechTicketTtlSeconds = 200;
  await signIn(page);
  const rows = await inReadingMode(page, [message({ id: BLOCKED_ID,
    content: "The run finished.\n\n- the budget landed\n- the rewrite is a draft", content_html: BLOCKED_HTML })]);
  await rows[0].dispatch("click", {});
  await page.settle();
  assert.equal(page.el("read-steer-count").text(), "1 of 3");
  await page.el("read-next").click();
  assert.equal(page.el("read-aloud-stop").hidden, false, "the bar's Stop folded away during the jump");
  assert.equal(page.el("read-aloud-label").text(), "Pause", "Read turned into a Stop under the thumb during the jump");
  await page.el("read-aloud").click();
  assert.equal(page.el("read-aloud").getAttribute("data-active"), "true", "a tap on Pause during the jump left reading mode");
  await page.settle();
  assert.equal(page.el("read-steer-count").text(), "2 of 3", "the jump did not land");
  assert.equal(page.el("read-aloud-stop").hidden, false);
});

/** What the root tells the stylesheet about the strip (`scrubber-full-width`): "playing", "paused" or null. */
const readStrip = (page) => page.documentElement.getAttribute("data-read-strip");

test("`scrubber-full-width`: the root says whether the strip's read plays or is held, and nothing once it stops", async () => {
  // The owner, 2026-10-27: the scrubber "full width and flush with the top of the bottom row of the
  // controls. Those other controls you don't need to access while we are in active playback mode."
  // The stylesheet hides them by this attribute; held, only the second row stays away, and a stop
  // brings everything back.
  const { page, rows } = await blockedRead();
  assert.equal(readStrip(page), null, "the root claims a strip with reading mode on and nothing playing");
  await rows[0].dispatch("click", {});
  await page.settle();
  assert.equal(page.el("read-steer").hidden, false, "the premise: the strip is up");
  assert.equal(readStrip(page), "playing", "a read playing does not lay the phone out for playback");
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(page.el("read-aloud-label").text(), "Resume", "the premise: the read is held");
  assert.equal(readStrip(page), "paused", "a held read still says it plays, so the chips stay away");
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(readStrip(page), "playing", "the resumed read does not say it plays again");
  await page.el("read-aloud-stop").click();
  await page.settle();
  assertReadingModeLeft(page, "the bar's Stop");
  assert.equal(readStrip(page), null, "the playback layout outlived the read");

  // A tap on the block being read stops it too; a message of one block draws no strip, and no layout.
  // (`#2003`: the Read press itself restarts the first row.)
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(readStrip(page), "playing");
  await rows[0].dispatch("click", { target: blockElements(rows[0])[0] });
  await page.settle();
  assert.equal(page.el("read-steer").hidden, true, "the premise: the tap stopped the read");
  assert.equal(readStrip(page), null, "a read stopped by a tap kept the playback layout");
  await rows[1].dispatch("click", {});
  await page.settle();
  assert.equal(page.el("read-aloud-label").text(), "Pause", "the premise: the one-block read plays");
  assert.equal(readStrip(page), null, "a one-block read, which draws no strip, laid the phone out for one");
});

test("`scrubber-full-width`: a jump that waits for its block keeps the strip and the layout, and a Stop then ends both", async () => {
  // On a phone the strip is a row of the layout: hidden for a jump's wait, the list would grow into its
  // room and the second row and the chips come back for the moment of a Next.
  const page = newPage();
  page.enableStreamedAudio();
  page.speechBlocks[BLOCKED_ID] = BLOCKED_KINDS;
  page.speechTicketTtlSeconds = 200;
  await signIn(page);
  const rows = await inReadingMode(page, [message({ id: BLOCKED_ID,
    content: "The run finished.\n\n- the budget landed\n- the rewrite is a draft", content_html: BLOCKED_HTML })]);
  await rows[0].dispatch("click", {});
  await page.settle();
  const blocks = page.el("read-timeline").children.length;
  await page.el("read-next").click();
  assert.equal(page.el("read-steer").hidden, false, "the strip went for the jump's wait");
  // `#2058`: the count says where the press asked to go at once; the voice follows.
  assert.equal(page.el("read-steer-count").text(), "2 of 3", "the held strip does not say where the press asked to go");
  assert.equal(page.el("read-timeline").children.length, blocks, "the held strip lost its timeline");
  assert.equal(readStrip(page), "playing", "the playback layout dropped for the jump's wait");
  // `#828 voice-page-read-nav-center`: React keeps its place in the row through the wait, which stays centred,
  // and waits too.
  assert.deepStrictEqual([page.el("read-react").hidden, page.el("read-react").disabled], [false, true],
    "React left the row, or can be pressed, through the jump's wait");
  await page.settle();
  assert.equal(page.el("read-steer-count").text(), "2 of 3", "the jump did not land");
  assert.equal(page.el("read-react").disabled, false, "React still waits once the jump landed");
  assert.equal(readStrip(page), "playing");

  await page.el("read-next").click();
  assert.equal(page.el("read-steer").hidden, false, "the premise: the strip is held for the jump");
  await page.el("read-aloud-stop").click();
  await page.settle();
  assertReadingModeLeft(page, "the bar's Stop during a jump");
  assert.equal(readStrip(page), null, "the playback layout outlived a read stopped mid-jump");
  assert.equal(page.el("read-timeline").children.length, 0, "the timeline outlived the read");
});

/** Every `@media (pointer: coarse)` body in the stylesheet, joined: the rules a phone gets. */
function coarseBodies() {
  const bodies = [];
  let from = 0;
  for (;;) {
    const at = CSS_CODE.indexOf("@media (pointer: coarse)", from);
    if (at < 0) return bodies.join("\n");
    const open = CSS_CODE.indexOf("{", at);
    let depth = 0;
    let end = open;
    for (; end < CSS_CODE.length; end += 1) {
      if (CSS_CODE[end] === "{") depth += 1;
      else if (CSS_CODE[end] === "}" && (depth -= 1) === 0) break;
    }
    bodies.push(CSS_CODE.slice(open + 1, end));
    from = end;
  }
}

test("`scrubber-full-width`: on a phone the strip playing is a full-width row on the dock, the second row and the chips hidden; a desk is untouched", () => {
  const phone = coarseBodies();
  const rule = (selector) => {
    const blocks = cssRules(phone, selector);
    assert.ok(blocks.length > 0, `no phone rule for "${selector}"`);
    return blocks.join("\n");
  };
  const strip = rule(":root[data-read-strip] #read-steer");
  assert.match(strip, /bottom:\s*0;/, "the strip does not stand on the dock");
  assert.match(strip, /inset-inline:\s*0;/);
  assert.match(strip, /max-width:\s*none;/, "the strip is still narrower than the screen");
  assert.match(strip, /margin-inline:\s*0;/);
  assert.match(strip, /padding:[^;]*safe-area-inset-right[^;]*safe-area-inset-left[^;]*;/,
    "the full-width strip's insets are not the safe area's on both sides");
  // The list ends at its top edge: the screen keeps the strip's measured height under the list, and the
  // list's foot keeps no second room for it.
  assert.match(rule(":root[data-read-strip] #screen-main"), /padding-bottom:\s*var\(--read-steer-height, 0px\);/,
    "the list runs under the strip");
  // `#2277`: on each reader, which no longer inherit them (by the text: the rule parser splits a
  // selector at the commas inside its `:is`). The lists' boxes and the pill keep no room for the strip;
  // everything standing on the chips' foot stands on the strip.
  assert.match(phone, /:root\[data-read-strip\] :is\(#status-line, #autoplay-turn, #pull-refresh, #channel-composer, #voice-composer, #pane-discord, #side-composer, #side-pane, #side-list, #scroll-area, #doc-body\)\s*\{\s*--read-steer-clearance:\s*0px !important;/,
    "the list's foot keeps room for a strip it no longer runs under");
  assert.match(phone, /:root\[data-read-strip\] :is\(#scroll-tools, #pull-refresh, #status-line, #autoplay-turn, #read-steer, #discuss-panel, #discuss-current-section\)\s*\{\s*--chips-foot:\s*max\(calc\(var\(--read-steer-height, 0px\) \+ 0\.5rem\)/,
    "the chips, the pill and the turn banner do not stand on the strip");
  assert.match(PAGE_CODE, /"--read-steer-height"[\s\S]*?\.observe\(el\("read-steer"\)\)/, "nothing measures the strip's height");
  // Playing: the second row (in the dock or the header) and the chips go. Held: the second row only.
  assert.match(rule(":root[data-read-strip] #control-bar"), /display:\s*none;/, "the second row stays up during playback");
  // (By the text: the rule parser splits a selector at the commas inside its `:has`.)
  assert.match(phone, /:root\[data-read-strip\]\[data-bar-placement="top"\](?::not\(\[data-screen="(?:settings|help)"\]\))* #topbar[^{]*\{\s*display:\s*none;/,
    "the header holding only the bar stays up during playback");
  // A header gone this way is not `hidden`, so the body takes the notch's inset over (`#197`).
  assert.match(phone, /:root\[data-read-strip\]\[data-bar-placement="top"\](?::not\(\[data-screen="(?:settings|help)"\]\))* #topbar \+ #frame-body\s*\{\s*padding-top:\s*env\(safe-area-inset-top\);/,
    "the header gone for playback leaves the list under the notch");
  // (The thread list's boxes, #side-composer, #side-pane and #side-list, are in the `:is` above.)
  // `#837 voice-page-jump-to-reading`: all but the way back to the message being read, while it is up (by the text,
  // as above).
  assert.match(phone, /:root\[data-read-strip="playing"\] #scroll-tools:not\(:has\(> #jump-reading:not\(\[hidden\]\)\)\),\s*:root\[data-read-strip="playing"\] #scroll-tools > :not\(#jump-reading\)\s*\{\s*display:\s*none;/,
    "the chips stay up while the read plays");
  assert.equal(cssRules(phone, ":root[data-read-strip] #scroll-tools").length + cssRules(phone, ':root[data-read-strip="paused"] #scroll-tools').length,
    0, "the chips are hidden while the read is held too");
  // A desk is untouched: every rule that reads the attribute is inside a phone's query.
  const uses = (css) => (css.match(/data-read-strip/g) || []).length;
  assert.equal(uses(CSS_CODE), uses(phone), "a playback layout rule applies outside a coarse pointer");
  // A desk's strip floats instead, so the Documents reader keeps the chips'
  // and the strip's measured room under the document, and the scroller
  // keeps the same room as its inset while Documents shows: the last
  // blocks can scroll clear of the navigator, and a landing never puts
  // its block under it.
  assert.match(cssBlock("#doc-body"),
    /padding:[^;]*var\(--scroll-tools-clearance, 0px\)[^;]*var\(--read-steer-clearance, 0px\)\);/,
    "the document keeps no foot room for what floats over it");
  assert.match(cssBlock(':root[data-pane="docs"] #screen-main #scroll-area'),
    /scroll-padding-bottom:\s*calc\(var\(--scroll-tools-clearance, 0px\) \+ var\(--read-steer-clearance, 0px\)\);/,
    "a Documents landing can still put its block under the strip");
});

test("`#442 read-strip-order`: the phone tile gives Stop a fourth column on Pause's left, only while it shows", () => {
  // On Read's LEFT: Read, the Pause reached for without looking, keeps the edge under the thumb,
  // so a blind tap to pause never lands on a Stop that has just appeared where Read was.
  assert.match(cssBlock("#control-pane:has(> #read-aloud-stop:not([hidden]))"),
    /grid-template-columns:\s*3\.5rem 3\.5rem 1fr 1fr;/, "the tile has no column for Stop beside Pace's narrow one (#3448)");
  const stop = cssBlock("#control-pane #read-aloud-stop");
  assert.match(stop, /grid-column:\s*3;/, "Stop is not beside Pause, on its left");
  assert.match(stop, /grid-row:\s*1 \/ span 2;/);
  assert.match(cssBlock("#control-pane:has(> #read-aloud-stop:not([hidden])) #read-aloud"), /grid-column:\s*4;/,
    "Read gave up the edge under the thumb to Stop");
  const pane = HTML_CODE.slice(HTML_CODE.indexOf('id="control-pane"'));
  assert.ok(pane.indexOf('id="read-speed"') < pane.indexOf('id="read-aloud-stop"') &&
    pane.indexOf('id="read-aloud-stop"') < pane.indexOf('id="read-aloud"'), "Stop is not between Pace and Read in the markup, so Tab reaches it out of order");
  assert.match(/<button id="read-aloud-stop"[^>]*>/.exec(HTML_CODE)[0], /(?:^|\s)hidden(?=[\s>])/, "the bar's Stop ships on screen");
});

/** A strip whose drawn box follows the offset the page writes, as the desk's stylesheet applies it. */
function deskStrip(page, { left = 450, top = 620, width = 380, height = 60, desk = true } = {}) {
  const strip = page.el("read-steer");
  page.el("read-steer-grip").getClientRects = () => (desk ? [{}] : []);
  strip.getBoundingClientRect = () => {
    const dx = desk ? parseFloat(strip.style.getPropertyValue("--read-steer-dx")) || 0 : 0;
    const dy = desk ? parseFloat(strip.style.getPropertyValue("--read-steer-dy")) || 0 : 0;
    return { left: left + dx, top: top + dy, right: left + dx + width, bottom: top + dy + height, width, height };
  };
  page.documentElement.clientWidth = 1280;
  page.documentElement.clientHeight = 800;
}

const stripOffset = (page) => [
  page.el("read-steer").style.getPropertyValue("--read-steer-dx"),
  page.el("read-steer").style.getPropertyValue("--read-steer-dy"),
];

test("`#442 read-strip-order`: on a desk the strip is dragged by its grip, held in the window, and remembered", async () => {
  const store = new Map();
  const { page, rows } = await blockedRead({ store });
  deskStrip(page);
  await rows[0].dispatch("click", {});
  await page.settle();
  assert.deepEqual(stripOffset(page), ["", ""], "a strip never moved is not docked");
  const grip = page.el("read-steer-grip");
  await grip.dispatch("pointerdown", { button: 0, pointerId: 1, clientX: 460, clientY: 640 });
  await grip.dispatch("pointermove", { pointerId: 1, clientX: 400, clientY: 340 });
  assert.deepEqual(stripOffset(page), ["-60px", "-300px"], "the strip does not follow the pointer");
  await grip.dispatch("pointerup", { pointerId: 1 });
  assert.equal(page.el("read-steer").getAttribute("data-moved"), "true");
  assert.match(store.get("vibe-talk.voice.read-steer-offset") || "", /"x":-60/, "the place is not remembered");

  // Held inside the window: dragged far off its top-left corner, it stops at the corner.
  await grip.dispatch("pointerdown", { button: 0, pointerId: 1, clientX: 400, clientY: 340 });
  await grip.dispatch("pointermove", { pointerId: 1, clientX: -2000, clientY: -2000 });
  await grip.dispatch("pointerup", { pointerId: 1 });
  assert.deepEqual(stripOffset(page), ["-450px", "-620px"], "the strip left the window");
  // The keyboard: an arrow moves it, Home docks it, as a double-click does.
  await grip.dispatch("keydown", { key: "ArrowRight" });
  assert.deepEqual(stripOffset(page), ["-438px", "-620px"], "ArrowRight did not move the strip");
  await grip.dispatch("keydown", { key: "Home" });
  assert.deepEqual(stripOffset(page), ["", ""], "Home did not dock the strip");
  assert.equal(store.has("vibe-talk.voice.read-steer-offset"), false, "a docked strip still has a place remembered");
  await grip.dispatch("keydown", { key: "ArrowUp", shiftKey: true });
  assert.deepEqual(stripOffset(page), ["0px", "-48px"], "Shift+ArrowUp did not move the strip by the larger step");

  // A reload puts it back where it was left, the next time a read shows it. (Only the strip's key
  // carried over: the rest of this storage remembers the channel view, which `blockedRead` opens.)
  const key = "vibe-talk.voice.read-steer-offset";
  const again = await blockedRead({ store: new Map([[key, store.get(key)]]) });
  deskStrip(again.page);
  await again.rows[0].dispatch("click", {});
  await again.page.settle();
  assert.deepEqual(stripOffset(again.page), ["0px", "-48px"], "the strip forgot where it was put");
  await again.page.el("read-steer-grip").dispatch("dblclick");
  assert.deepEqual(stripOffset(again.page), ["", ""], "a double-click on the grip did not dock the strip");
});

test("`#442 read-strip-order`: a phone keeps the strip docked whatever a desk remembered", async () => {
  const store = new Map([["vibe-talk.voice.read-steer-offset", JSON.stringify({ x: -100, y: -200 })]]);
  const { page, rows } = await blockedRead({ store });
  deskStrip(page, { desk: false });
  await rows[0].dispatch("click", {});
  await page.settle();
  assert.deepEqual(stripOffset(page), ["", ""], "a phone's strip moved off the chips row");
  await page.el("read-steer-grip").dispatch("pointerdown", { button: 0, pointerId: 1, clientX: 10, clientY: 10 });
  await page.el("read-steer-grip").dispatch("pointermove", { pointerId: 1, clientX: 90, clientY: 90 });
  assert.deepEqual(stripOffset(page), ["", ""], "a strip with no grip drawn was dragged");
  // The stylesheet applies the offset, and draws the grip, only in the desk's regime.
  assert.match(cssBlockIn(DESKTOP_QUERY, "#read-steer"), /translate:\s*var\(--read-steer-dx, 0px\) var\(--read-steer-dy, 0px\)/);
  assert.doesNotMatch(cssBlockOutside(DESKTOP_QUERY, "#read-steer"), /translate/, "the offset applies on a phone");
  assert.match(cssBlockOutside(DESKTOP_QUERY, "#read-steer-grip"), /display:\s*none/, "the grip is drawn on a phone");
  assert.match(cssBlockIn(DESKTOP_QUERY, "#read-steer-grip"), /display:\s*inline-flex/);
});

test("`#2266 vibe-talk-doc-reader-navigator-campaign`: on a desk the strip is resized by its handle, clamped, and remembered", async () => {
  const store = new Map();
  const { page, rows } = await blockedRead({ store });
  deskStrip(page, { width: 544 });
  page.el("read-steer-resize").getClientRects = () => [{}];
  const stripWidth = () => page.el("read-steer").style.getPropertyValue("--read-steer-width");
  await rows[0].dispatch("click", {});
  await page.settle();
  // The usual width stands until the handle is dragged.
  assert.equal(stripWidth(), "544px", "the strip does not stand at its usual width");
  const handle = page.el("read-steer-resize");
  // The strip is centred, so its right edge tracks the pointer at twice
  // the drag distance: +50px of pointer is +100px of width.
  await handle.dispatch("pointerdown", { button: 0, pointerId: 1, clientX: 800, clientY: 640 });
  await handle.dispatch("pointermove", { pointerId: 1, clientX: 850, clientY: 640 });
  assert.equal(stripWidth(), "644px", "the strip does not follow the handle");
  await handle.dispatch("pointerup", { pointerId: 1 });
  assert.equal(store.get("vibe-talk.voice.read-steer-width"), "644", "the width is not remembered");
  // The keyboard: an arrow widens it, Home restores the usual width.
  await handle.dispatch("keydown", { key: "ArrowRight" });
  assert.equal(stripWidth(), "660px", "ArrowRight did not widen the strip");
  await handle.dispatch("keydown", { key: "Home" });
  assert.equal(stripWidth(), "544px", "Home did not restore the usual width");
  assert.equal(store.get("vibe-talk.voice.read-steer-width"), "544");
  // Clamped: dragged far past either end it stops at the ends.
  await handle.dispatch("pointerdown", { button: 0, pointerId: 1, clientX: 800, clientY: 640 });
  await handle.dispatch("pointermove", { pointerId: 1, clientX: -2000, clientY: 640 });
  await handle.dispatch("pointerup", { pointerId: 1 });
  assert.equal(stripWidth(), "360px", "the width went under its minimum");
  // A reload applies the remembered width.
  const again = await blockedRead({ store: new Map([["vibe-talk.voice.read-steer-width", store.get("vibe-talk.voice.read-steer-width")]]) });
  deskStrip(again.page, { width: 360 });
  again.page.el("read-steer-resize").getClientRects = () => [{}];
  await again.rows[0].dispatch("click", {});
  await again.page.settle();
  assert.equal(again.page.el("read-steer").style.getPropertyValue("--read-steer-width"), "360px",
    "the strip forgot its width");
  await again.page.el("read-steer-resize").dispatch("dblclick");
  assert.equal(again.page.el("read-steer").style.getPropertyValue("--read-steer-width"), "544px",
    "a double-click on the handle did not restore the usual width");
  // The stylesheet applies the width, and draws the handle, only in the desk's regime.
  assert.match(cssBlockIn(DESKTOP_QUERY, "#read-steer"), /width:\s*var\(--read-steer-width/);
  assert.doesNotMatch(cssBlockOutside(DESKTOP_QUERY, "#read-steer"), /--read-steer-width/, "the width applies on a phone");
  assert.match(cssBlockOutside(DESKTOP_QUERY, "#read-steer-resize"), /display:\s*none/, "the handle is drawn on a phone");
  assert.match(cssBlockIn(DESKTOP_QUERY, "#read-steer-resize"), /display:\s*inline-flex/);
});

test("`#451 read-strip-followups`: a read started with s outside reading mode has the bar's Stop, and Read pauses it", async () => {
  // From `#442`'s handoff: s reads one message without entering the mode, and that read had no
  // bar Stop — Read, pressed to stop it, entered reading mode instead and left it playing.
  const page = newPage();
  page.enableStreamedAudio();
  page.enableAbort();
  await signIn(page);
  await showDiscord(page, [
    message({ id: "1000000000000000001", content: "one block" }),
    message({ id: "1000000000000000002", author_id: "1000000000000000012", content: "another block",
      timestamp: "2026-08-19T05:31:00.000Z" }),
  ]);
  assert.equal(page.el("read-aloud-label").text(), "Read", "the premise: reading mode is off");
  assert.equal(page.el("read-aloud").getAttribute("data-active"), "false", "the premise: reading mode is off");
  assert.equal(page.el("read-aloud-stop").hidden, true, "the premise: no Stop before anything plays");
  await press(page, page.el("scroll-area"), "ArrowDown");
  await press(page, page.el("scroll-area"), "s");
  await page.settle();
  assertReactAlone(page, "the premise");
  assert.equal(page.el("read-aloud-stop").hidden, false, "a read started with s has no Stop in the bar");
  assert.equal(page.el("read-aloud-label").text(), "Pause", "Read does not pause a read started with s");
  assert.equal(page.el("read-aloud").getAttribute("aria-pressed"), "false", "starting the read entered reading mode");
  assert.equal(page.el("read-aloud").getAttribute("data-active"), "true", "the one-off read does not light its Pause as a session's does");
  // `#2283`: the same facts on the root for the dock gates, and the react-only strip named on the screen.
  assert.equal(page.documentElement.hasAttribute("data-read-active"), true, "the root does not say a read is on");
  assert.equal(page.documentElement.hasAttribute("data-read-stop"), true, "the root does not say Stop stands");
  assert.equal(page.el("screen-main").hasAttribute("data-react-steer"), true, "the screen does not name the react-only strip");
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(page.el("read-aloud-label").text(), "Resume", "Read did not hold the read started with s");
  assert.equal(page.audio.state, "suspended", "the held read's clock is still running");
  assert.equal(page.el("read-aloud").getAttribute("aria-pressed"), "false", "pausing it entered reading mode");
  assert.equal(page.el("read-aloud-stop").hidden, false, "a held read started with s lost the bar's Stop");
  await page.el("read-aloud-stop").click();
  await page.settle();
  assertReadingModeLeft(page, "the bar's Stop on a read started with s");

  // Still being fetched, it cannot be paused, so Read itself is the Stop that cancels it — and
  // pressing it there does not enter the mode over the fetch. The preparation is held open, so
  // the read stays in that window until it is let go, by which time nobody wants it.
  let releasePrepare = () => {};
  const prepareHeld = new Promise((resolve) => { releasePrepare = resolve; });
  page.prepareHold = () => prepareHeld;
  // The second message: the first's preparation survived its read, so asking for it again would
  // play at once and never stand in the window this half is about.
  await press(page, page.el("scroll-area"), "ArrowDown");
  await press(page, page.el("scroll-area"), "s");
  assert.equal(page.el("read-aloud-label").text(), "Stop", "a read still being fetched is not offered its Stop");
  assert.equal(page.el("read-aloud").getAttribute("data-active"), "true", "the fetched read lights no way out");
  assert.equal(page.el("read-aloud").getAttribute("aria-pressed"), "false", "the fetched read entered reading mode");
  await page.el("read-aloud").click();
  await page.settle();
  assertReadingModeLeft(page, "Read as Stop on a read still being fetched");
  releasePrepare();
  await page.settle();
  assert.equal(page.el("read-aloud-label").text(), "Read", "the cancelled fetch still started a read");
  assertReadingModeLeft(page, "the cancelled fetch let go");
});

test("`#451 read-strip-followups`: a moved strip is held in the window again when the chips row grows", async () => {
  // The strip's place is an offset from where it docks on the chips row. The row growing — a chip
  // arriving, the row wrapping — lifts that docked place, and an offset clamped against the old
  // place can stand the strip partly out of the window with no resize to pull it back.
  const page = newPage(new Map(), SCRIPT, (p) => p.enableResizeObserver());
  page.enableStreamedAudio();
  page.enableAbort();
  page.speechBlocks[BLOCKED_ID] = BLOCKED_KINDS;
  await signIn(page);
  const rows = await inReadingMode(page, [
    message({ id: BLOCKED_ID, content: "The run finished.\n\n- the budget landed\n- the rewrite is a draft",
      content_html: BLOCKED_HTML }),
  ]);
  const base = { left: 450, top: 620 };
  const strip = page.el("read-steer");
  page.el("read-steer-grip").getClientRects = () => [{}];
  strip.getBoundingClientRect = () => {
    const dx = parseFloat(strip.style.getPropertyValue("--read-steer-dx")) || 0;
    const dy = parseFloat(strip.style.getPropertyValue("--read-steer-dy")) || 0;
    return { left: base.left + dx, top: base.top + dy, right: base.left + dx + 380,
      bottom: base.top + dy + 60, width: 380, height: 60 };
  };
  page.documentElement.clientWidth = 1280;
  page.documentElement.clientHeight = 800;
  await rows[0].dispatch("click", {});
  await page.settle();
  const grip = page.el("read-steer-grip");
  await grip.dispatch("pointerdown", { button: 0, pointerId: 1, clientX: 460, clientY: 640 });
  await grip.dispatch("pointermove", { pointerId: 1, clientX: -2000, clientY: -2000 });
  await grip.dispatch("pointerup", { pointerId: 1 });
  assert.deepEqual(stripOffset(page), ["-450px", "-620px"], "the premise: the strip is not held at the window's corner");
  // The chips row grows by 60px, so the docked place stands 60px higher; the window does not change.
  base.top = 560;
  page.el("scroll-tools").textContent = "Expand all";
  page.resized(page.el("scroll-tools"));
  await page.settle();
  assert.deepEqual(stripOffset(page), ["-450px", "-560px"],
    "the chips grew and left the moved strip 60px out of the window's top");
  // And the held place is where the next grip key starts from, not the offset the growth overtook.
  await grip.dispatch("keydown", { key: "ArrowDown" });
  assert.deepEqual(stripOffset(page), ["-450px", "-548px"],
    "a grip key after the growth started from the place the window no longer allows");
  // The composer's growth holds it by the same call, where the box's top edge is written: the
  // fixture lays no box out, so this half is read where it is written, as its neighbours are: in the page's
  // code, its modules included (web/src/view/shell `createChipsOverComposer`, `#624 voice-page-modularity`).
  // `#2277`: written through the geometry owner, on the elements that read it.
  const composerTop = PAGE_CODE.indexOf('writeGeometry("--composer-top"');
  assert.ok(composerTop >= 0 && PAGE_CODE.slice(composerTop, composerTop + 400).includes("placeReadSteer()"),
    "the composer moving the strip's band holds no moved strip in the window");
});

test("`#451 read-strip-followups`: the list of keys names the reading strip grip's keys", async () => {
  const page = newPage();
  await signIn(page);
  await showDiscord(page, [message({ id: "1000000000000000001", content: "one block" })]);
  const listed = page.el("keyboard-keys").descendants().filter((node) => node.tagName === "kbd").map((node) => node.textContent);
  const said = page.el("keyboard-keys").text();
  assert.ok(listed.some((keys) => keys.includes("Shift+") && keys.includes("←")),
    `the grip's Shift+arrows are not in the list of keys: ${listed.join(", ")}`);
  assert.match(said, /reading controls' grip/, "the list does not say whose arrows those are");
  assert.match(said, /Home docks|docks it on the chips row/, "the list does not say Home docks the strip");
  const shortcuts = page.el("read-steer-grip").getAttribute("aria-keyshortcuts") || "";
  assert.match(shortcuts, /ArrowLeft/, "the grip does not say its arrows to a screen reader");
  assert.match(shortcuts, /Home/, "the grip does not say Home to a screen reader");
});

test("a read in blocks on a ticket with under five minutes left prepares the row again first", async () => {
  // Its last block is asked for minutes after the tap; a ticket that ends part-way through is a
  // read that stops with "could not be played".
  const page = newPage();
  page.enableStreamedAudio();
  page.speechBlocks[BLOCKED_ID] = BLOCKED_KINDS;
  page.speechTicketTtlSeconds = 200;
  await signIn(page);
  const rows = await inReadingMode(page, [message({ id: BLOCKED_ID,
    content: "The run finished.\n\n- the budget landed\n- the rewrite is a draft", content_html: BLOCKED_HTML })]);
  const before = page.prepareCalls.length;
  await rows[0].dispatch("click", {});
  await page.settle();
  assert.equal(page.prepareCalls.length, before + 1, "the read started on a ticket about to end");
  assert.deepEqual(page.prepareCalls.at(-1).ids, [BLOCKED_ID]);
  // THE CONTROL: with the whole ten minutes the tap prepares nothing.
  const fresh = newPage();
  fresh.enableStreamedAudio();
  fresh.speechBlocks[BLOCKED_ID] = BLOCKED_KINDS;
  await signIn(fresh);
  const freshRows = await inReadingMode(fresh, [message({ id: BLOCKED_ID,
    content: "The run finished.\n\n- the budget landed\n- the rewrite is a draft", content_html: BLOCKED_HTML })]);
  const freshBefore = fresh.prepareCalls.length;
  await freshRows[0].dispatch("click", {});
  await fresh.settle();
  assert.equal(fresh.prepareCalls.length, freshBefore, "a fresh ticket was prepared again");
});

test("blocks the page draws DIFFERENTLY from the server's list still read block by block, with no block lit", async () => {
  // The negative control for the mapping: when the two walks disagree, lighting block k would light
  // the wrong words. The row stays lit and counted; no block is.
  const { page, rows } = await blockedRead({ kinds: [{ kind: "paragraph", spoken: true },
    { kind: "quote", spoken: true }, { kind: "item", spoken: true }] });
  await rows[0].dispatch("click", {});
  await page.settle();
  const row = page.el("discord-log").children[0];
  assert.equal(blockOf(page.audioStreams[0].url), "0");
  assert.equal(page.el("read-steer-count").text(), "1 of 3");
  assert.equal(litBlock(row), "", "a block was lit though the page and the server disagree about the blocks");
});

test("a block that says nothing is drawn and skipped, and a message of ONE block reads whole as before", async () => {
  const { page, rows } = await blockedRead({ kinds: [{ kind: "paragraph", spoken: true },
    { kind: "item", spoken: false }, { kind: "item", spoken: true }] });
  await rows[0].dispatch("click", {});
  await page.settle();
  assert.equal(page.el("read-steer-count").text(), "1 of 2");
  page.audioStreams[0].controller.bytes(joined(wavHeader(1000, 1), pcm(0x2000)));
  await page.settle();
  assert.equal(blockOf(page.audioStreams[1].url), "2", "the silent block was asked for");

  await rows[1].dispatch("click", {});
  await page.settle();
  const whole = page.audioStreams.at(-1);
  assert.match(whole.url, /ticket-for-1000000000000000002\?selection=tap-[0-9a-f]{16}&reason=tap$/, "a one-block message was read by block");
  assertReactAlone(page, "a one-block read");
  const mark = page.el("discord-log").children[1].descendants().find((n) => n.className === "msg-author reading-mark");
  assert.equal(mark.text(), "reading");
});

test("the blocks of a message heard to its end archive it once, after the last block ends", async () => {
  const { page, rows } = await blockedRead();
  await rows[0].dispatch("click", {});
  await page.settle();
  const tenFrames = () => joined(wavHeader(1000, 1), pcm(...new Array(10).fill(0x2000)));
  for (let at = 0; at < 3; at += 1) {
    page.audioStreams[at].controller.bytes(tenFrames());
    await page.settle();
    page.audioStreams[at].controller.drop();
    await page.settle();
  }
  // Three blocks scheduled, plus the one pre-roll silence before the cold first block (`#1800`).
  assert.equal(page.audio.sources.filter((source) => source.buffer.getChannelData(0)[0] !== 0).length, 3,
    "not every block was scheduled");
  assert.equal(page.audio.sources.length, 4, "the cold first block got no pre-roll, or a gapless one was padded");
  for (const source of page.audio.sources.slice(0, -1)) source.onended();
  await page.settle();
  assert.deepEqual(page.dismissCalls, [], "archived before the last block ended");
  page.audio.sources.at(-1).onended();
  await page.settle();
  assert.deepEqual(page.dismissCalls, [{ messages: [BLOCKED_ID] }]);
  // `#2864 vibe-talk-react-keeps-reading`: the strip stays for React's moment after the read, then goes.
  assert.equal(page.el("read-steer").hidden, false, "the strip went from under the thumb as the read ended");
  page.expireTimers(sourceConstant("READ_END_REACT_MS"));
  await page.settle();
  assert.equal(page.el("read-steer").hidden, true);
  // `#1800`: the output stays alive for the keep-alive after the read ends, so a following read
  // never starts cold; once it lapses the output is let go.
  assert.equal(page.audio.state, "running", "the output was dropped the moment the read ended");
  assert.equal(page.expireTimers(25000), 1, "no keep-alive suspension was armed");
  await page.settle();
  assert.equal(page.audio.state, "suspended", "the output was held open past the keep-alive");
});

test("`#886 voice-page-autoplay`: going on from a read in blocks keeps the media keys and the audio output to the next read", async () => {
  // A phone locked in a pocket, listening by ear: the next read starts from no gesture, which could not take either
  // back once given up; so going on gives them up no more than a jump does (`readJumping`).
  const { page, rows } = await blockedRead({ store: new Map([["vibe-talk.voice.autoplay", "1"]]), mediaSession: true });
  await rows[0].dispatch("click", {});
  await page.settle();
  const tenFrames = () => joined(wavHeader(1000, 1), pcm(...new Array(10).fill(0x2000)));
  for (let at = 0; at < 3; at += 1) {
    page.audioStreams[at].controller.bytes(tenFrames());
    await page.settle();
    page.audioStreams[at].controller.drop();
    await page.settle();
  }
  assert.equal(typeof page.mediaSession.handlers.nexttrack, "function", "the premise: a read in blocks holds the media keys");
  let suspends = 0;
  const suspend = page.audio.suspend;
  page.audio.suspend = async () => { suspends += 1; return suspend(); };
  const states = page.mediaSession.states.length;
  for (const source of page.audio.sources) source.onended();
  await page.settle();
  assert.deepEqual(page.dismissCalls, [{ messages: [BLOCKED_ID] }]);
  assert.match(page.audioStreams.at(-1).url, /ticket-for-1000000000000000002/, "the read in blocks did not go on to the next message");
  assert.equal(suspends, 0, "the audio output was given up between the reads");
  // The next read, of one block, lets the keys go as such a read always has; the end of the read before it did not.
  assert.deepEqual(page.mediaSession.states.slice(states), ["none"], "the media keys were let go at the end of the read as well");
});

// --- `#379 read-aloud-sentences`: the sentence being said, inside the block being read ------------

/** A page reading a message whose first block is three sentences, with the highlight API or not. */
async function sentencedRead(withHighlights = true) {
  const page = newPage();
  page.enableStreamedAudio();
  page.enableAbort();
  const highlights = withHighlights ? page.enableHighlights() : null;
  page.speechBlocks[BLOCKED_ID] = [{ kind: "paragraph", spoken: true, chars: 40 },
    { kind: "item", spoken: true, chars: 1 }, { kind: "item", spoken: true, chars: 1 }];
  await signIn(page);
  const rows = await inReadingMode(page, [message({ id: BLOCKED_ID,
    content: "One two three. Four five six! Seven eight?\n\n- a\n- b",
    content_html: "<p>One two three. Four five six! Seven eight?</p>\n<ul>\n<li>a</li>\n<li>b</li>\n</ul>\n" })]);
  return { page, rows, highlights };
}

/** The words the sentence highlight covers, or "" when there is none. */
function litSentence(highlights) {
  const lit = highlights.get("read-aloud-sentence");
  if (!lit) return "";
  const [range] = lit.ranges;
  assert.equal(range.start[0], range.end[0], "the fixture's sentences are each in one text node");
  return range.start[0].textContent.slice(range.start[1], range.end[1]);
}

test("THE SENTENCE BEING SAID is lit inside the block being read, by its share of the block's audio", async () => {
  // No request per sentence: each would be a pause as long as the voice's first audio.
  const { page, rows, highlights } = await sentencedRead();
  await rows[0].dispatch("click", {});
  await page.settle();
  const stream = page.audioStreams[0];
  // A fifth of a second has arrived, due half a second from now: the block's length is still the
  // estimate from what it says, 40 characters at 0.068 s, 2.72 s.
  stream.controller.bytes(joined(wavHeader(1000, 1), pcm(...new Array(200).fill(0x2000))));
  await page.settle();
  page.audio.currentTime = 0.5;
  assert.equal(page.expireTimers(150), 1, "nothing looked for the sentence being said");
  await page.settle();
  assert.equal(litSentence(highlights), "One two three.");
  // 1.4 s has arrived, and 1.36 s of it said: half the estimate, where by what has arrived it would
  // be nearly all of it.
  page.audio.currentTime = 0.6;
  stream.controller.bytes(pcm(...new Array(1200).fill(0x2000)));
  await page.settle();
  page.audio.currentTime = 0.5 + 1.36;
  page.expireTimers(150);
  await page.settle();
  assert.equal(litSentence(highlights), "Four five six!", "the estimate did not move the light on");
  // All of it arrives, before the first part has run out: two seconds long. Its length is now the
  // audio's own.
  page.audio.currentTime = 0.6;
  stream.controller.bytes(pcm(...new Array(600).fill(0x2000)));
  await page.settle();
  stream.controller.drop();
  await page.settle();
  page.audio.currentTime = 0.5 + 1.9;
  page.expireTimers(150);
  await page.settle();
  assert.equal(litSentence(highlights), "Seven eight?");
  // `#3238`: the light resyncs to the audio in both directions. Holding the
  // furthest share kept a short estimate's mistake for the rest of the
  // segment - sentences ahead, then standing still while the voice caught
  // up - so a corrected position moves it, bounded inside its segment.
  page.audio.currentTime = 0.5 + 0.2;
  page.expireTimers(150);
  await page.settle();
  assert.equal(litSentence(highlights), "One two three.", "the light kept a stale estimate");
  // The block itself is still lit, and the sentence goes with the read. Stopped by a tap on the
  // row being read, as ever: the Read button pauses a playing read now (`#434`).
  assert.equal(litBlock(page.el("discord-log").children[0]), "p:One two three. Four five six! Seven eight?");
  await page.el("discord-log").children[0].dispatch("click", {});
  await page.settle();
  assert.equal(highlights.has("read-aloud-sentence"), false, "the sentence stayed lit after the read stopped");
  assert.equal(page.expireTimers(150), 0, "the page kept looking for a sentence with nothing being read");
});

test("a stall in the middle of a block holds the sentence light through the silence, and it never runs ahead", async () => {
  // `#472 gate-flake-hardening`. On a loaded host the browser check saw the light reach the third
  // sentence and go back to the second: an underrun's silence was counted as speech.
  const { page, rows, highlights } = await sentencedRead();
  await rows[0].dispatch("click", {});
  await page.settle();
  const stream = page.audioStreams[0];
  const look = async (at) => {
    page.audio.currentTime = at;
    page.expireTimers(150);
    await page.settle();
    return litSentence(highlights);
  };
  // A fifth of a second, due at 0.5 s, runs out at 0.7 s, and nothing more comes until 1.5 s: the
  // clock runs on through a silence nobody has measured yet, and 0.2 s of speech is still the first
  // sentence, not the second the clock alone reaches.
  stream.controller.bytes(joined(wavHeader(1000, 1), pcm(...new Array(200).fill(0x2000))));
  await page.settle();
  assert.equal(await look(1.5), "One two three.", "the light ran on into the stall");
  // The next piece comes at 1.5 s, due a doubled lead later, at 2.5 s: 1.8 s of silence after 0.2 s of
  // speech. 0.55 s said of an estimated 2.72 s is the first sentence still.
  stream.controller.bytes(pcm(...new Array(600).fill(0x2000)));
  await page.settle();
  assert.equal(await look(2.85), "One two three.", "the light ran on through the silence");
  // The rest arrives, 2.72 s of speech in all, and the block is whole. Its length is its speech,
  // not its speech and the silence: nothing goes back, and each sentence comes as it is said.
  page.audio.currentTime = 2.9;
  stream.controller.bytes(pcm(...new Array(1920).fill(0x2000)));
  await page.settle();
  stream.controller.drop();
  await page.settle();
  assert.equal(await look(2.9), "One two three.", "the block's arrival moved the light");
  assert.equal(await look(4.1), "Four five six!", "1.8 s of 2.72 s said is the second sentence");
  assert.equal(await look(4.5), "Seven eight?", "2.2 s of 2.72 s said is the third sentence");
});

test("`#3509 elevenlabs-marker-drift`: at 120% the sentence marker follows the audio's own pauses to the speaker, through a pause and resume", async () => {
  // Owner UI P0 177. Four sentences of one length, said at 120% at nothing
  // like one rate: 1.6 s, 0.6 s, 0.6 s and 1.6 s of speech, with 0.4 s of
  // the voice's own pause between each pair, behind 0.2 s of head silence.
  // Character share alone puts the boundaries at 1.4 s, 2.8 s and 4.2 s of
  // the 5.6 s loud stretch, so the marker runs ahead into the first two
  // pauses and then stands behind the fourth sentence. The samples also
  // take 0.25 s to reach the speaker, as a Bluetooth route makes them, and
  // the raw audio clock is that far ahead of anything heard.
  const page = newPage(new Map([["vibe-talk.voice.read-speed", "120"]]));
  page.readAloud = { backend: "elevenlabs", label: "ElevenLabs", playback: "audio", local_only: false,
    pacing: { min: 50, max: 200, step: 1, own_max: 120 } };
  page.enableStreamedAudio();
  page.enableAbort();
  const highlights = page.enableHighlights();
  const sentences = ["Aaaa bbbb cccc.", "Dddd eeee ffff.", "Gggg hhhh iiii.", "Jjjj kkkk llll."];
  page.speechBlocks[BLOCKED_ID] = [{ kind: "paragraph", spoken: true, chars: sentences.join(" ").length },
    { kind: "item", spoken: true, chars: 1 }, { kind: "item", spoken: true, chars: 1 }];
  await signIn(page);
  const rows = await inReadingMode(page, [message({ id: BLOCKED_ID,
    content: `${sentences.join(" ")}\n\n- a\n- b`,
    content_html: `<p>${sentences.join(" ")}</p>\n<ul>\n<li>a</li>\n<li>b</li>\n</ul>\n` })]);
  await rows[0].dispatch("click", {});
  await page.settle();
  assert.equal(page.prepareCalls.at(-1).speed, 1.2, "the premise: the read wasn't asked for at 120%");
  page.audio.outputLatency = 0.25;
  const quiet = (ms) => new Array(ms).fill(0);
  const loud = (ms) => new Array(ms).fill(0x2000);
  const stream = page.audioStreams[0];
  stream.controller.bytes(joined(wavHeader(1000, 1),
    pcm(...quiet(200), ...loud(1600), ...quiet(400), ...loud(600), ...quiet(400),
      ...loud(600), ...quiet(400), ...loud(1600), ...quiet(200))));
  await page.settle();
  stream.controller.drop();
  await page.settle();
  const spoken = [...page.audio.sources].find((source) => source.buffer.getChannelData(0).some((s) => s !== 0));
  assert.ok(spoken, "the premise: no speech was scheduled");
  // Seconds of the loud stretch that have reached the speaker: the first
  // sample's own scheduling, its head silence, and the route's latency.
  const heard = async (said) => {
    page.audio.currentTime = spoken.startedAt + 0.2 + 0.25 + said;
    page.expireTimers(150);
    await page.settle();
    return litSentence(highlights);
  };
  assert.equal(await heard(0.1), sentences[0]);
  assert.equal(await heard(1.7), sentences[0], "the marker ran ahead into the first pause");
  assert.equal(await heard(1.95), sentences[0], "the second sentence lit before its samples reached the speaker");
  assert.equal(await heard(2.1), sentences[1]);
  // A hold that spends five minutes of wall time and every timer armed
  // under it: the marker stands on the sentence heard, and resuming
  // doesn't spend the hold as speech.
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(page.audio.state, "suspended", "the premise: Pause didn't stop the audio clock");
  const heldAt = page.audio.currentTime;
  page.setClock(page.clock() + 5 * 60_000);
  page.expireTimers(150);
  page.expireTimers(250);
  await page.settle();
  assert.equal(page.audio.currentTime, heldAt, "the held audio clock moved");
  assert.equal(litSentence(highlights), sentences[1], "the marker moved on while the read was held");
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(page.audio.state, "running", "Resume didn't start the audio clock again");
  assert.equal(litSentence(highlights), sentences[1], "Resume spent the hold as speech");
  assert.equal(await heard(2.9), sentences[1], "the marker ran ahead into the second pause");
  assert.equal(await heard(3.1), sentences[2]);
  assert.equal(await heard(3.9), sentences[2], "the marker ran ahead into the third pause");
  assert.equal(await heard(4.1), sentences[3], "the marker stood behind the sentence being heard");
  assert.equal(await heard(5.5), sentences[3]);
});

test("`#3509 elevenlabs-marker-drift`: a pace changed mid-read re-enters at the scaled words heard, and the marker follows the new audio's pauses from there", async () => {
  // The owner's actual question — "I have pacing set to 120%, but maybe
  // the advancement of the cursor is not synchronized with pacing" —
  // answered directly, on the retake `#3505 reader-exact-resume` made:
  // a pace press isn't a replay, so the new audio is entered at the
  // words already heard, scaled to the new pace, rather than at its
  // top. Four sentences of one length. At 100% the marker stands 2.1 s
  // into the loud stretch, in the second sentence, which is 2,300 ms
  // of that audio with its head silence; the same words are
  // round(2300 * 100 / 120) = 1,917 ms of 120% audio, or 1.717 s into
  // its loud stretch once the 0.2 s head is out. The new audio divides
  // its sentences completely differently: its pauses end at 0.9, 2.8
  // and 3.6 s of 4.4 s, where the shares say about 1.12, 2.24 and
  // 3.35 and the 100% audio said 2.0, 3.0 and 4.0. The first pause
  // stands inside the skip, breath and all, so it isn't evidence the
  // cursor may take — that boundary keeps its share, behind the entry
  // point either way — while the two pauses still to be heard place
  // the boundaries ahead. Neither two minutes of wall time nor a hold
  // may spend any of it, and the route keeps its 0.25 s throughout.
  const page = newPage(new Map([["vibe-talk.voice.read-speed", "100"]]));
  page.readAloud = { backend: "elevenlabs", label: "ElevenLabs", playback: "audio", local_only: false,
    pacing: { min: 50, max: 200, step: 1, own_max: 120 } };
  page.enableStreamedAudio();
  page.enableAbort();
  const highlights = page.enableHighlights();
  const sentences = ["Aaaa bbbb cccc.", "Dddd eeee ffff.", "Gggg hhhh iiii.", "Jjjj kkkk llll."];
  page.speechBlocks[BLOCKED_ID] = [{ kind: "paragraph", spoken: true, chars: sentences.join(" ").length },
    { kind: "item", spoken: true, chars: 1 }, { kind: "item", spoken: true, chars: 1 }];
  await signIn(page);
  const rows = await inReadingMode(page, [message({ id: BLOCKED_ID,
    content: `${sentences.join(" ")}\n\n- a\n- b`,
    content_html: `<p>${sentences.join(" ")}</p>\n<ul>\n<li>a</li>\n<li>b</li>\n</ul>\n` })]);
  await rows[0].dispatch("click", {});
  await page.settle();
  assert.equal(page.prepareCalls.at(-1).speed, 1, "the premise: the read didn't start at 100%");
  page.audio.outputLatency = 0.25;
  const quiet = (ms) => new Array(ms).fill(0);
  const loud = (ms) => new Array(ms).fill(0x2000);
  const feed = async (stream, samples) => {
    stream.controller.bytes(joined(wavHeader(1000, 1), pcm(...samples)));
    await page.settle();
    stream.controller.drop();
    await page.settle();
    return [...page.audio.sources].filter((s) => s.buffer.getChannelData(0).some((x) => x !== 0)).at(-1);
  };
  let spoken = await feed(page.audioStreams[0],
    [...quiet(200), ...loud(1600), ...quiet(400), ...loud(600), ...quiet(400),
      ...loud(600), ...quiet(400), ...loud(1600), ...quiet(200)]);
  const heard = async (said) => {
    page.audio.currentTime = spoken.startedAt + 0.2 + 0.25 + said;
    page.expireTimers(150);
    await page.settle();
    return litSentence(highlights);
  };
  assert.equal(await heard(2.1), sentences[1], "the premise: the 100% marker wasn't on its audio");
  const streams = page.audioStreams.length;
  page.el("read-speed-box").value = "120";
  await page.el("read-speed-box").dispatch("change", {});
  await page.settle();
  page.expireTimers(sourceConstant("READ_SPEED_SETTLE_MS"));
  await page.settle();
  assert.ok(page.prepareCalls.some((asked) => asked.speed === 1.2),
    `nothing was prepared at 120%: ${JSON.stringify(page.prepareCalls)}`);
  assert.equal(page.audioStreams.length, streams + 1, "the block wasn't read again at the new pace");
  assert.equal(blockOf(page.audioStreams.at(-1).url), "0", "the retake left the block being read");
  spoken = await feed(page.audioStreams.at(-1),
    [...quiet(200), ...loud(600), ...quiet(140), ...loud(10), ...quiet(150), ...loud(1600),
      ...quiet(300), ...loud(500), ...quiet(300), ...loud(800), ...quiet(200)]);
  // The skip itself, before any marker claim: 4,800 samples arrived
  // at 1,000 Hz and 4,800 - 1,917 were scheduled, so the retake
  // dropped the scaled words heard — not nothing, as a replay from
  // the top would, and not the unscaled 2,300 ms, which would have
  // skipped words nobody heard at the faster pace.
  assert.equal(spoken.buffer.length, 4800 - 1917,
    "the retake didn't enter the new audio at the scaled words heard");
  // Seconds of the new loud stretch that have reached the speaker.
  // The trimmed buffer opens loud at 1.717 s of that stretch, so its
  // own scheduling is the entry point and every look is measured
  // from there; the head silence isn't in this audio any more.
  const inNewAudio = async (said) => {
    page.audio.currentTime = spoken.startedAt + (said - 1.717) + 0.25;
    page.expireTimers(150);
    await page.settle();
    return litSentence(highlights);
  };
  // Wall time alone moves nothing: the audio clock is the only clock,
  // and at the entry point the marker is where the words heard put
  // it in the new audio — the second sentence still, where a replay
  // from the top would light the first.
  page.setClock(page.clock() + 2 * 60_000);
  assert.equal(await inNewAudio(1.717), sentences[1],
    "the retake replayed the block, or two minutes of wall time spent speech");
  // A second of the scheduled audio is still the second sentence,
  // because the voice's pause doesn't end until 2.8 s. The share
  // (2.24 s) and the unscaled skip, which would stand at 3.1 s by
  // now, both name the third.
  assert.equal(await inNewAudio(2.717), sentences[1],
    "the share, or an unscaled skip, moved the marker ahead of the 120% voice");
  // A hold just before that boundary, held far past every timer:
  // Resume lands on the same side of it, and only the audio crosses it.
  assert.equal(await inNewAudio(2.75), sentences[1]);
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(page.audio.state, "suspended", "the premise: Pause didn't stop the audio clock");
  const heldAt = page.audio.currentTime;
  page.setClock(page.clock() + 2 * 60_000);
  page.expireTimers(150);
  page.expireTimers(250);
  await page.settle();
  assert.equal(page.audio.currentTime, heldAt, "the held audio clock moved");
  assert.equal(litSentence(highlights), sentences[1], "the marker crossed the boundary while held");
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(page.audio.state, "running");
  assert.equal(await inNewAudio(2.75), sentences[1], "Resume spent the hold as speech");
  assert.equal(await inNewAudio(2.9), sentences[2], "the audio crossed the boundary and the marker didn't");
  assert.equal(await inNewAudio(3.5), sentences[2], "the marker ran ahead into the last pause");
  assert.equal(await inNewAudio(3.7), sentences[3]);
});

// --- `#486 read-aloud-pieces`: a block read in pieces --------------------------------------------

/** The cases src/render.rs `read_pieces` is held to: the page cuts each the same way. */
const PIECES_FIXTURE = JSON.parse(readFileSync(join(WEB, "..", "tests", "fixtures", "read_aloud_pieces.json"), "utf8"));

test("THE PAGE CUTS A BLOCK INTO THE PIECES THE SERVER READS IT IN, case by case", () => {
  const { readPieces } = SPEECH_PIECES;
  for (const { name, text, pieces, alone } of PIECES_FIXTURE.cases) {
    assert.deepEqual(readPieces(text, alone === true).map(({ start, end }) => text.slice(start, end)), pieces, name);
  }
  // The control: a bullet typed as a dash is a sentence, not a piece, and a short block is whole.
  assert.equal(readPieces("Intro.\n- a\n- b").length, 1);
  assert.equal(readPieces("").length, 0);
});

test("`read-chunk-balance`: no block of the timeline takes most of its width, and a block's pieces stand together", () => {
  const weights = (chars) => SPEECH_PIECES.readTimelineWeights(chars);
  // The owner's read as it was: 53 words and 8, 325px and 45px of the line. By the square root it is
  // under three to one; and one block among many short ones is held to twice the mean.
  const [long, short] = weights([330, 45]);
  assert.ok(long / (long + short) < 0.75, `the long block takes ${long / (long + short)} of the line`);
  const many = weights([2000, 40, 40, 40, 40, 40]);
  const mean = [2000, 40, 40, 40, 40, 40].map(Math.sqrt).reduce((a, b) => a + b) / 6;
  assert.ok(Math.abs(many[0] - 2 * mean) < 0.001, `the long block is not held to twice the mean: ${many}`);
  assert.ok(many[0] / many.reduce((a, b) => a + b) < 0.5, "one block of six takes most of the line");
  assert.match(cssBlock(".read-timeline-block[data-continues]"), /margin-inline-start:\s*-0\.1rem;/,
    "a block's pieces do not stand closer together than two blocks");
});

/** A page reading a paragraph of typed bullets as three pieces, and a list item after it as a fourth. */
async function piecedRead() {
  const page = newPage();
  page.enableStreamedAudio();
  page.enableAbort();
  const highlights = page.enableHighlights();
  const piece = (at, chars) => ({ kind: "paragraph", spoken: true, chars, element: 0, piece: at, pieces: 3 });
  page.speechBlocks[BLOCKED_ID] = [piece(0, 6), piece(1, 8), piece(2, 11),
    { kind: "item", spoken: true, chars: 4, element: 1, piece: 0, pieces: 1 }];
  await signIn(page);
  const rows = await inReadingMode(page, [message({ id: BLOCKED_ID,
    content: "Intro:\n• one two.\n• three four.\n\n- tail",
    content_html: "<p>Intro:<br>\n• one two.<br>\n• three four.</p>\n<ul>\n<li>tail</li>\n</ul>\n" })]);
  return { page, rows, highlights };
}

test("A PARAGRAPH OF TYPED BULLETS IS READ IN PIECES: counted and stepped one by one, its block lit throughout", async () => {
  // The owner, 2026-10-23: a message whose bullets were "•" lines was one stretch on the controller.
  const { page, rows, highlights } = await piecedRead();
  await rows[0].dispatch("click", {});
  await page.settle();
  const row = () => page.el("discord-log").children[0];
  assert.equal(page.el("read-steer-count").text(), "1 of 4");
  assert.equal(blockOf(page.audioStreams[0].url), "0");
  assert.match(litBlock(row()), /^p:Intro:/);
  await page.el("read-next").click();
  await page.settle();
  assert.equal(page.el("read-steer-count").text(), "2 of 4");
  assert.equal(blockOf(page.audioStreams.at(-1).url), "1");
  assert.match(litBlock(row()), /^p:Intro:/, "the paragraph went dark while its second piece was read");
  // The light inside the block is the piece being read, whole, when it is one sentence.
  const stream = page.audioStreams.at(-1);
  stream.controller.bytes(joined(wavHeader(1000, 1), pcm(...new Array(300).fill(0x2000))));
  await page.settle();
  page.audio.currentTime = page.audio.sources.at(-1).startedAt + 0.1;
  page.expireTimers(150);
  await page.settle();
  assert.equal(litSentence(highlights), "• one two.");
  await page.el("read-next").click();
  await page.settle();
  await page.el("read-next").click();
  await page.settle();
  assert.equal(page.el("read-steer-count").text(), "4 of 4");
  assert.equal(litBlock(row()), "li:tail");
});

test("a tap on a block read in pieces jumps to its FIRST piece", async () => {
  const { page, rows } = await piecedRead();
  await rows[0].dispatch("click", {});
  await page.settle();
  const row = page.el("discord-log").children[0];
  const tail = everyElement(row).find((node) => String(node.tagName).toLowerCase() === "li");
  await row.dispatch("click", { target: tail });
  await page.settle();
  assert.equal(page.el("read-steer-count").text(), "4 of 4");
  const paragraph = everyElement(page.el("discord-log").children[0]).find((node) => String(node.tagName).toLowerCase() === "p");
  await page.el("discord-log").children[0].dispatch("click", { target: paragraph });
  await page.settle();
  assert.equal(page.el("read-steer-count").text(), "1 of 4", "a tap on the paragraph went to its last piece");
});

test("pieces the page cuts otherwise than the server still read in order, the block lit and no piece lit", async () => {
  // A mismatch costs the light its precision, never the read: here the server says the paragraph is two pieces.
  const page = newPage();
  page.enableStreamedAudio();
  page.enableAbort();
  const highlights = page.enableHighlights();
  page.speechBlocks[BLOCKED_ID] = [{ kind: "paragraph", spoken: true, chars: 6, element: 0, piece: 0, pieces: 2 },
    { kind: "paragraph", spoken: true, chars: 20, element: 0, piece: 1, pieces: 2 }];
  await signIn(page);
  const rows = await inReadingMode(page, [message({ id: BLOCKED_ID, content: "Intro:\n• one two.\n• three four.",
    content_html: "<p>Intro:<br>\n• one two.<br>\n• three four.</p>\n" })]);
  await rows[0].dispatch("click", {});
  await page.settle();
  assert.equal(page.el("read-steer-count").text(), "1 of 2");
  assert.match(litBlock(page.el("discord-log").children[0]), /^p:Intro:/);
  page.audioStreams[0].controller.bytes(joined(wavHeader(1000, 1), pcm(...new Array(300).fill(0x2000))));
  await page.settle();
  page.audio.currentTime = page.audio.sources.at(-1).startedAt + 0.1;
  page.expireTimers(150);
  await page.settle();
  // The block's own sentences, the first of which runs from its first words across the line break.
  const lit = highlights.get("read-aloud-sentence");
  assert.ok(lit, "nothing was lit inside the block");
  assert.equal(lit.ranges[0].start[0].textContent, "Intro:", "a piece the page could not find was lit");
});

test("a block of one sentence lights no sentence, and a browser without the highlight API looks for none", async () => {
  const { page, rows, highlights } = await sentencedRead();
  await rows[0].dispatch("click", {});
  await page.settle();
  await page.el("read-next").click();
  await page.settle();
  page.audioStreams.at(-1).controller.bytes(joined(wavHeader(1000, 1), pcm(...new Array(200).fill(0x2000))));
  await page.settle();
  page.expireTimers(150);
  await page.settle();
  assert.equal(litSentence(highlights), "", "a one-sentence block lit a sentence as well as itself");

  // THE CONTROL: without the API, the read goes on block by block and nothing looks for sentences.
  const plain = await sentencedRead(false);
  await plain.rows[0].dispatch("click", {});
  await plain.page.settle();
  plain.page.audioStreams[0].controller.bytes(joined(wavHeader(1000, 1), pcm(...new Array(200).fill(0x2000))));
  await plain.page.settle();
  assert.equal(plain.page.expireTimers(150), 0, "the page looked for a sentence it cannot light");
  assert.equal(plain.page.el("read-steer-count").text(), "1 of 3");
});

// --- `#380 read-aloud-timeline`: the read as a line of its blocks ----------------------------------

test("THE TIMELINE shows the read's longer blocks wider, marks where the read is, and jumps", async () => {
  const { page, rows } = await blockedRead({ kinds: [{ kind: "paragraph", spoken: true, chars: 30 },
    { kind: "item", spoken: true, chars: 10 }, { kind: "item", spoken: true, chars: 20 }] });
  await rows[0].dispatch("click", {});
  await page.settle();
  // `#2624`: chunks stand boxed inside their outlined groups (a paragraph
  // alone, then the list's two items together); the line's chunks are its blocks.
  const line = () => page.el("read-timeline").descendants().filter((node) => node.className === "read-timeline-block");
  assert.equal(line().length, 3, "the timeline does not show the read's three blocks");
  assert.deepEqual(page.el("read-timeline").children.map((wrap) => wrap.children.length), [1, 2],
    "the timeline does not nest the paragraph and the list in two groups");
  // `read-chunk-balance`: by the square root of how long each is (`readTimelineWeights`).
  assert.deepEqual(line().map((button) => button.getAttribute("style")),
    ["--block-weight: 5.477", "--block-weight: 3.162", "--block-weight: 4.472"], "the longer blocks are not drawn wider");
  assert.deepEqual(line().map((button) => button.getAttribute("aria-current")), ["true", "false", "false"]);

  await line()[2].click();
  await page.settle();
  assert.equal(blockOf(page.audioStreams.at(-1).url), "2", "a tap on the third block did not read from it");
  assert.equal(page.el("read-steer-count").text(), "3 of 3");
  assert.deepEqual(line().map((button) => button.getAttribute("aria-current")), ["false", "false", "true"]);
  assert.deepEqual(line().map((button) => button.getAttribute("data-heard") !== null), [true, true, false],
    "the blocks before the one being read are not marked as passed");

  // Stopped by a tap on the row being read: the Read button pauses a playing read now (`#434`).
  await page.el("discord-log").children[0].dispatch("click", {});
  await page.settle();
  assert.equal(line().length, 0, "the timeline outlived the read");
});

// --- `#290 speech-ticket-refresh`: a prepared URL is never played after its ticket has ended ----------
//
// The server's tickets last `expires_in_seconds` (ten minutes) from when it minted them, and a tap that
// hands the player a URL whose ticket has gone gets a 404 and "that message could not be played", with
// no way back. So the page keeps a deadline per prepared row, counted from just before it asked, and a
// row past it is a row with nothing prepared: the tap prepares it again, once, and reads it by the
// authenticated route when that fails.

/** The prepare requests made since `from` that asked for message `id`. */
const preparedAgain = (page, from, id) => page.prepareCalls.slice(from).filter((call) => (call.ids || []).includes(id)).length;

test("`#290 speech-ticket-refresh`: a prepared URL is played until the last millisecond of its ticket, counted from before the prepare request went, and at that moment its row is prepared again and the new URL played", async () => {
  const ID = "1000000000000000001";
  const tap = async (script, late) => {
    const page = newPage(new Map(), script);
    // The server takes five seconds to answer: counted from the answer, the URL would outlive its ticket by that.
    page.prepareResponseDelayMs = 5_000;
    await signIn(page);
    const requestedAt = page.clock();
    const rows = await inReadingMode(page, [message({ id: ID })]);
    assert.equal(page.clock(), requestedAt + 5_000, "the premise: the prepare answer did not take its five seconds");
    const before = page.prepareCalls.length;
    page.setClock(requestedAt + page.speechTicketTtlSeconds * 1000 - (late ? 0 : 1));
    page.speechTicketSuffix = "-again";
    await rows[0].dispatch("click", {});
    await page.settle();
    return { again: preparedAgain(page, before, ID), url: page.players[0] && page.players[0].url, spoke: page.speakCalls.length };
  };
  const early = await tap(SCRIPT, false);
  assert.equal(early.again, 0, "a URL a millisecond short of its ticket's end was prepared again");
  assert.match(early.url, new RegExp(`^/api/v1/speech/ticket-for-${ID}\\?selection=tap-`), "the prepared URL was not played");
  const at = await tap(SCRIPT, true);
  assert.equal(at.again, 1, `the tap at its ticket's end prepared its row ${at.again} times, not once`);
  assert.match(at.url, new RegExp(`^/api/v1/speech/ticket-for-${ID}-again\\?selection=tap-`), `the URL whose ticket had ended was played: ${at.url}`);
  assert.equal(at.spoke, 0, "a refresh that worked fell back to the slower route");
  // The control: the deadline counted from the answer. Five seconds later than the ticket's, the dead URL is played.
  const fromAnswer = await tap(await brokenModule([{ file: "src/view/voice/read-aloud.ts",
    find: "    const until = { mono: requestedAt.mono + lifetimeMs, wall: requestedAt.wall + lifetimeMs };",
    replace: "    const answeredAt = speechDeadlineNow();\n    const until = { mono: answeredAt.mono + lifetimeMs, wall: answeredAt.wall + lifetimeMs };" }]), true);
  assert.match(fromAnswer.url, new RegExp(`ticket-for-${ID}\\?selection=`),
    "the negative control, counting from the answer, did not play the dead URL, so the check above proves nothing");
});

test("`#290 speech-ticket-refresh`: a phone that slept through the ticket's end prepares the row again, though the monotonic clock stood still while it slept (negative control: the deadline kept on that clock alone)", async () => {
  const ID = "1000000000000000001";
  const tap = async (script) => {
    const page = newPage(new Map(), script);
    await signIn(page);
    const rows = await inReadingMode(page, [message({ id: ID })]);
    const before = page.prepareCalls.length;
    // A minute of reading, then the phone is locked for a quarter of an hour, and unlocked.
    page.setClock(page.clock() + 60_000);
    page.sleep(15 * 60_000);
    page.speechTicketSuffix = "-again";
    await rows[0].dispatch("click", {});
    await page.settle();
    return { page, again: preparedAgain(page, before, ID), url: page.players[0] && page.players[0].url };
  };
  const slept = await tap(SCRIPT);
  assert.equal(slept.again, 1, `the tap after the phone slept prepared its row ${slept.again} times, not once`);
  assert.match(slept.url, new RegExp(`^/api/v1/speech/ticket-for-${ID}-again\\?selection=tap-`),
    `the URL whose ticket ended while the phone slept was played: ${slept.url}`);
  assert.deepEqual(slept.page.speakCalls, [], "a refresh that worked fell back to the slower route");
  const control = await tap(await brokenModule([{ file: "src/core/speech/prepared.ts",
    find: "now.mono < entry.until.mono && now.wall < entry.until.wall", replace: "now.mono < entry.until.mono" }]));
  assert.match(control.url, new RegExp(`ticket-for-${ID}\\?selection=`),
    "the negative control, on the monotonic clock alone, did not play the dead URL, so the check above proves nothing");
});

test("`#290 speech-ticket-refresh`: a tap after the ticket has ended, when preparing the row again fails, reads it by the authenticated route and never plays the dead URL", async () => {
  const ID = "1000000000000000001";
  const page = newPage();
  await signIn(page);
  const rows = await inReadingMode(page, [message({ id: ID })]);
  const before = page.prepareCalls.length;
  page.prepareFails = true;
  page.setClock(page.clock() + page.speechTicketTtlSeconds * 1000 + 60_000);
  await rows[0].dispatch("click", {});
  await page.settle();
  assert.ok(preparedAgain(page, before, ID) >= 1, "the tap did not try to prepare its row again");
  assert.deepEqual(page.speakCalls, [ID], "a failed refresh did not fall back to the authenticated route");
  assert.equal(page.players.length, 1, "more than one player was built");
  assert.doesNotMatch(page.players[0].url, /ticket-for/, `the URL whose ticket had ended was played: ${page.players[0].url}`);
  assert.equal(page.players[0].playCount, 1, "the audio fetched by the authenticated route was not played");
});

test("`#290 speech-ticket-refresh`: each row's URL keeps its own ticket's deadline — a row prepared by a later tap is still played as prepared when one prepared earlier has to be prepared again — and the screen's own preparation renews the rows whose tickets have ended", async () => {
  const [FIRST, LATER, THIRD] = ["1000000000000000001", "1000000000000000002", "1000000000000000003"];
  const said = (id, author, content, hour) => message({ id, author_id: author, content, timestamp: `2026-08-19T0${hour}:31:00.000Z` });
  const page = newPage();
  const stream = await withLiveChannel(page, [said(FIRST, "1000000000000000011", "first", 4)]);
  const rowOf = (id) => page.el("discord-log").children.find((li) => String(li.getAttribute("data-ids")).split(" ").includes(id));
  const tap = async (id) => {
    await rowOf(id).dispatch("click", {});
    await page.settle();
    const player = page.players.at(-1);
    await player.end();
    await page.settle();
    return player.url;
  };
  const start = page.clock();
  await readButton(page).click();
  await page.settle();
  // (`#2003`: the press also starts that row, preparing it as a tap does.)
  assert.deepEqual(page.prepareCalls[0].ids, [FIRST], "the premise: turning Read on did not prepare the row");
  assert.equal(page.pure("readAloudOwner().nowPlaying ? readAloudOwner().nowPlaying.id : null"), FIRST,
    "the premise: turning Read on did not start the row");
  page.pure("readAloudOwner().stopReading()");
  await page.settle();
  // Five minutes on, a message arrives, and a tap on it prepares it alone.
  page.setClock(start + 300_000);
  await deliver(page, stream, sseMessage(said(LATER, "1000000000000000012", "later", 5)));
  let before = page.prepareCalls.length;
  assert.match(await tap(LATER), new RegExp(`ticket-for-${LATER}\\?`), "the premise: the later row was not read as prepared");
  assert.deepEqual(page.prepareCalls.slice(before).map((call) => call.ids), [[LATER]], "the premise: the tap did not prepare its row alone");
  // Ten minutes from the first: its ticket has ended, and the later row's has five minutes left.
  page.setClock(start + page.speechTicketTtlSeconds * 1000);
  page.speechTicketSuffix = "-again";
  before = page.prepareCalls.length;
  const later = await tap(LATER);
  assert.equal(preparedAgain(page, before, LATER), 0, "the later row, its ticket alive, was prepared again");
  assert.match(later, new RegExp(`^/api/v1/speech/ticket-for-${LATER}\\?selection=`), `the later row's prepared URL was not played: ${later}`);
  const first = await tap(FIRST);
  assert.equal(preparedAgain(page, before, FIRST), 1, "the first row, its ticket ended, was not prepared again exactly once");
  assert.match(first, new RegExp(`^/api/v1/speech/ticket-for-${FIRST}-again\\?selection=`), `the first row's dead URL was played: ${first}`);
  assert.deepEqual(page.speakCalls, [], "a row fell back to the slower route");
  // Twenty minutes from the first: the later row's ticket ended at fifteen, and the first's renewed one at
  // twenty. A tap on a new row prepares it, and the screen's preparation behind it asks for both again.
  page.setClock(start + 2 * page.speechTicketTtlSeconds * 1000);
  await deliver(page, stream, sseMessage(said(THIRD, "1000000000000000013", "third", 6)));
  before = page.prepareCalls.length;
  await tap(THIRD);
  const asked = page.prepareCalls.slice(before).flatMap((call) => call.ids);
  assert.ok(asked.includes(FIRST) && asked.includes(LATER),
    `the screen's preparation did not renew the rows whose tickets had ended: ${JSON.stringify(page.prepareCalls.slice(before))}`);
});

test("with reading mode OFF a tap folds the message and speaks nothing", async () => {
  const page = newPage();
  await signIn(page);
  const rows = await showDiscord(page, [
    message({ id: "1000000000000000001", content: "z".repeat(4000) }),
  ]);

  await rows[0].dispatch("click", {});
  await page.settle();

  assert.deepEqual(readAloudMessages(page), [], "a tap outside reading mode spent a vendor call");
  assert.equal(rows[0].getAttribute("data-collapsed"), "false", "the tap did not fold instead");
});

test("leaving the channel view stops the reading rather than playing over the transcript", async () => {
  const page = newPage();
  await signIn(page);
  const rows = await inReadingMode(page, [message({ id: "1000000000000000001" })]);
  await rows[0].dispatch("click", {});
  await page.settle();

  await cycleView(page);
  await page.settle();

  assert.equal(page.players[0].paused, true, "audio kept playing after leaving the channel");
  assert.deepEqual(page.dismissCalls, [], "leaving the view archived the message");
});

test("THE BRIDGE IS RECOGNISED FROM THE FIRST RENDER, WITHOUT THE READER HAVING REPLIED", async () => {
  // The owner's report: every message in the channel was the same colour, including his own.
  //
  // The page learned which account this bridge posts as only as a side effect of a reply sent
  // from the app, or of the live feed delivering a `self_posted` message. Until one of those
  // happened `selfAuthorId` was null, so nothing was `me` — AND the bridge still counted as a
  // second bot, which turned "the only bot that is not us" into a coin toss the page declines to
  // call. Every row fell through to the third-party colour. The server knows the answer from its
  // own token and now says so.
  const page = newPage();
  await signIn(page);
  await showDiscord(page, [
    // The bridge, posting the owner's words on his behalf.
    message({ id: "1000000000000000001", author: "vibe-talk", author_id: "1000000000000000009", author_is_bot: true }),
    // The coding agent: the only OTHER bot in the channel.
    message({ id: "1000000000000000002", author: "MyDiscordBot", author_id: "20", author_is_bot: true }),
    // A person who is neither.
    message({ id: "1000000000000000003", author: "alice", author_id: "30", author_is_bot: false }),
  ]);

  assert.equal(whoOf(page, 0), "me", "the bridge's own messages are not recognised as the owner's");
  assert.equal(whoOf(page, 1), "coder", "the lone other bot was not taken to be the coding agent");
  assert.equal(whoOf(page, 2), "human", "a person was not drawn as one");

  // The three buckets are three DIFFERENT treatments, which is the whole complaint: they were one.
  const mine = cssBlock('#discord-log li.discord-message[data-who="me"]');
  const theirs = cssBlock('#discord-log li.discord-message[data-who="coder"]');
  assert.match(mine, /--mine/, "the owner's messages do not use the transcript's own colour");
  assert.match(theirs, /--theirs/, "the coding agent is not drawn as the transcript's other speaker");
});

test("without the server's answer the page still recognises nobody — which is why it is sent", async () => {
  // The control for the test above. An older server sends no `self_author_id`, and the page has to
  // degrade to the behaviour that had the bug rather than inventing an id: labelling somebody
  // else's messages as the owner's would be worse than labelling nobody's.
  const page = newPage();
  page.selfAuthorId = null;
  await signIn(page);
  await showDiscord(page, [
    message({ id: "1000000000000000001", author: "vibe-talk", author_id: "1000000000000000009", author_is_bot: true }),
    message({ id: "1000000000000000002", author: "MyDiscordBot", author_id: "20", author_is_bot: true }),
  ]);

  assert.notEqual(whoOf(page, 0), "me", "an id nobody supplied was invented");
  assert.equal(whoOf(page, 1), "unknown", "with two unidentified bots the coder guess must decline");
});

test("THE CODING AGENT'S MESSAGES RUN EDGE TO EDGE; THE OWNER'S KEEP THEIR INDENT", async () => {
  // The agent's messages are the thing this view exists to read, and they are long. The owner's
  // stay indented and coloured, so the two are still told apart by two signals either of which
  // would do alone.
  const coder = cssBlock('#discord-log li.discord-message[data-who="coder"]');
  assert.match(coder, /margin-left:\s*calc\(-/, "the agent's messages do not reclaim the gutter");
  assert.match(coder, /border-radius:\s*0/, "a full-width box with rounded corners is a card");
  assert.doesNotMatch(coder, /--speaker-inset/, "the agent's messages are still inset");

  const mine = cssBlock('#discord-log li.discord-message[data-who="me"]');
  assert.match(mine, /--speaker-inset/, "the owner's messages lost their indent");
  assert.match(mine, /--mine/, "the owner's messages lost their colour");
});

/**
 * Every rule, in every media block, that draws a channel row's own box — the row in any state, and
 * not a pseudo-element or anything inside it: its selectors and its body.
 */
const CHANNEL_ROW_RULES = [...CSS_CODE.matchAll(/([^{}]+)\{([^{}]*)\}/g)]
  .map((rule) => ({ selectors: rule[1].split(",").map((part) => part.trim()), body: rule[2] }))
  .filter(({ selectors }) => selectors.some((selector) =>
    /^#(discord|pinned)-log li\.discord-message(\[[^\]]*\]|:[a-z-]+(\([^)]*\))?)*$/.test(selector)));

test("...AND IT IS A RECTANGLE: FOUR SIDES AND SQUARE CORNERS, ON A PHONE AND ON A DESK", () => {
  // `#213 row-side-borders`. The owner, from a desktop browser: the agent's square boxes had borders
  // on the top and bottom and NOT on the left and right, which looked weird — and on a desk, where
  // the tile is held inside the reading column, there was no screen edge for the missing sides to
  // hide against. The tile takes the hairline every row has on all four sides, and keeps its square
  // corners; on a phone it still runs edge to edge, with its two sides at the screen's edges.
  //
  // The page suite lays nothing out. Chromium measures a non-zero left and right border on the
  // agent's tile at 412 and 1280, and no horizontal scroll at 360 (tests/offline_cache_browser.py).
  // What is checked here is that the hairline is still declared for every row, and that no rule for
  // a channel row, in any media block and in any state, takes a side away again.
  assert.match(cssRules(BASE_CSS, ".messages li").join("\n"), /(?<![-\w])border:\s*1px solid var\(--edge\)/,
    "the hairline every row is drawn with is gone from web/style.css");
  assert.ok(CHANNEL_ROW_RULES.length > 20, "the channel row's rules were not found, so nothing was checked");
  for (const { selectors, body } of CHANNEL_ROW_RULES) {
    const taken = takesASide(body);
    assert.equal(taken, null, `"${selectors.join(", ")}" takes a side off the row: ${taken}`);
  }
  for (const list of ["#discord-log", "#pinned-log"]) {
    const coder = cssBlock(`${list} li.discord-message[data-who="coder"]`);
    assert.match(coder, /border-radius:\s*0/, `${list}: the agent's tile has rounded corners again`);
    assert.doesNotMatch(coder, /(?<![-\w])border(-(left|right))?(-color)?:/,
      `${list}: the agent's tile draws its sides differently from the rest of its border`);
  }
  // ...and on a desk too, where the tile is inside the column rather than across the screen.
  assert.doesNotMatch(
    cssBlockIn("(min-width: 900px) and (pointer: fine)", '#discord-log li.discord-message[data-who="coder"]'),
    /border/, "the desktop block draws the agent's tile's border differently from a phone's");

  // The control: the check above goes red for the rule this replaced.
  assert.equal(takesASide("background: var(--theirs); border-left: none; border-right: none;"), "border-left: none");
  assert.equal(takesASide("border-width: 1px 0;"), "border-width: 1px 0");
  assert.equal(takesASide("border-inline-style: hidden;"), "border-inline-style: hidden");
  assert.equal(takesASide("border: 1px solid var(--edge); border-left: 3px solid var(--summary-tint);"), null);
});

test("MY OWN MESSAGES ARE READ ALREADY, BY DEFAULT, WITHOUT VISITING SETTINGS", async () => {
  const page = newPage();
  await signIn(page);
  assert.equal(page.el("mark-own-read").checked, true, "the default is not on");

  await showDiscord(page, [
    message({ id: "1000000000000000001", ...OWN }),
    message({ id: "1000000000000000002", ...CODER }),
  ]);

  assert.equal(whoOf(page, 0), "me");
  // `#549 own-read-stored`: read in the one read bit the server keeps, which it set at the message's
  // first sight, so the row is drawn from that bit as any row is — archived, with Unarchive.
  assert.equal(rowState(page, 0).archived, "true", "the owner's own message is not marked read");
  assert.equal(rowState(page, 1).archived, "false", "the agent's message was marked read too");
  assert.equal(doneButton(row(page, 0)).textContent, "Unarchive");
  // The server decided it; the page wrote nothing.
  assert.deepEqual(page.dismissCalls, [], "the page wrote a dismissal for a message nobody archived");
});

test("...and they are kept out of the queue, and turning the setting off leaves them where their read state put them", async () => {
  const page = newPage();
  await signIn(page);
  page.messages = [
    message({ id: "1000000000000000001", ...OWN }),
    message({ id: "1000000000000000002", ...CODER }),
  ];
  await showDiscord(page, page.messages);
  await chooseReadMode(page, "Fold read");

  assert.equal(
    page.el("discord-log").children.length,
    2,
    "Fold read took the reader's own words out of the list"
  );
  assert.equal(row(page, 0).getAttribute("data-archived"), "true", "the reader's own words are not drawn read");

  // `#549 own-read-stored`: the setting decides where a message STARTS. Turned off, what was already
  // seen keeps its read state, and nothing is read again for it.
  const reads = page.todoReads;
  await page.el("mark-own-read").setChecked(false);
  await page.settle();
  assert.equal(page.el("discord-log").children.length, 2, "turning the setting off changed the list");
  assert.equal(page.todoReads, reads, "turning the setting off read the queue again");
});

test("`#549 own-read-stored`: another device turning own messages read off or on moves the switch here, and no row", async () => {
  // The setting decides where a message's read state starts, at its first sight on the server; the
  // rows on screen are drawn from that state, which the change does not touch.
  const page = newPage();
  await signIn(page);
  await showDiscord(page, [
    message({ id: "1000000000000000001", ...OWN }),
    message({ id: "1000000000000000002", ...CODER }),
  ]);
  assert.equal(rowState(page, 0).archived, "true", "the premise: the owner's message is read");
  page.pure("deviceStorage()").setItem("vibe-talk.voice.mark-own-read", "0");
  page.pure("applySyncedSetting")("vibe-talk.voice.mark-own-read");
  await page.settle();
  assert.equal(page.el("mark-own-read").checked, false, "the switch does not say the synced choice");
  assert.equal(rowState(page, 0).archived, "true", "another device's off put a read message back");
  page.pure("deviceStorage()").setItem("vibe-talk.voice.mark-own-read", "1");
  page.pure("applySyncedSetting")("vibe-talk.voice.mark-own-read");
  await page.settle();
  assert.equal(page.el("mark-own-read").checked, true);
  assert.equal(rowState(page, 1).archived, "false", "another device's on marked the agent's message read");
});

test("`#549 own-read-stored`: a row of the reader's own words offers Unarchive, and e puts it back like any other", async () => {
  // The owner, 2026-10-26: "record the state that they are read and then I can toggle one individually
  // and it's perfectly valid."
  const page = await keyboardPageAtTop([
    message({ id: "1", ...OWN }),
    message({ id: "2", ...CODER }),
    message({ id: "3", ...CODER }),
  ]);
  const button = (id) => doneButton(channelRow(page, id));
  assert.equal(button("1").disabled, false, "the owner's own row withholds its button");
  assert.equal(button("1").textContent, "Unarchive", "the owner's own row is not drawn read");
  assert.equal(button("2").textContent, "Done");
  await press(page, page.el("scroll-area"), "ArrowDown");
  assert.equal(selectedId(page), "1");
  await pressHere(page, "e");
  assert.deepStrictEqual(page.restoreCalls.map((call) => call.messages), [["1"]], "e did not put his message back");
  assert.deepStrictEqual(page.dismissCalls, [], "e wrote a mark for a message already read");
  assert.equal(button("1").textContent, "Done", "his message put back is not drawn unread");
  // ...and it stays unread through the next read: nothing marks it again.
  await reReadChannel(page);
  assert.equal(button("1").textContent, "Done", "a read marked his message read again");
});

test("`#549 own-read-stored`: Apply to existing messages asks twice, marks his undone messages read, and Undo puts back exactly those", async () => {
  const page = newPage();
  page.storage.set("vibe-talk.voice.mark-own-read", "0");
  await signIn(page);
  await showDiscord(page, [
    message({ id: "1000000000000000001", ...OWN }),
    message({ id: "1000000000000000002", ...CODER }),
    message({ id: "1000000000000000003", ...OWN }),
  ]);
  // First seen while the setting was off: his messages started unread.
  assert.deepStrictEqual([0, 1, 2].map((i) => rowState(page, i).archived), ["false", "false", "false"]);
  await page.el("mark-own-read").setChecked(true);
  await page.settle();
  assert.deepStrictEqual([0, 1, 2].map((i) => rowState(page, i).archived), ["false", "false", "false"],
    "turning the setting on reached back to messages already seen");
  // The first press says what the second does, and writes nothing.
  await page.el("own-read-apply").click();
  await page.settle();
  assert.equal(page.ownReadApplies, 0, "the first press applied it");
  assert.match(page.el("own-read-state").textContent, /every message of yours/);
  assert.equal(page.el("own-read-apply").textContent, "Mark them read");
  await page.el("own-read-apply").click();
  await page.settle();
  assert.equal(page.ownReadApplies, 1);
  assert.equal(page.el("own-read-state").textContent, "Marked 2 of your messages read. Undo puts them back.");
  assert.deepStrictEqual([0, 1, 2].map((i) => rowState(page, i).archived), ["true", "false", "true"],
    "the channel was not drawn from what Apply marked");
  assert.equal(page.el("own-read-undo").hidden, false, "no Undo offered");
  await page.el("own-read-undo").click();
  await page.settle();
  assert.deepStrictEqual(page.restoreCalls.at(-1), { messages: ["1000000000000000001", "1000000000000000003"] });
  assert.equal(page.el("own-read-undo").hidden, true);
  assert.deepStrictEqual([0, 1, 2].map((i) => rowState(page, i).archived), ["false", "false", "false"],
    "Undo did not put his messages back");
  // A first press left alone is forgotten: the next press asks again.
  await page.el("own-read-apply").click();
  assert.equal(page.el("own-read-apply").textContent, "Mark them read");
  page.expireTimers(OWN_READ_APPLY_ARM_MS);
  await page.settle();
  assert.equal(page.el("own-read-apply").textContent, "Apply to existing messages");
});

test("`#549 own-read-stored`: a message of his arriving live, or sent from here, is drawn read at once, and the server's next answer stands", async () => {
  const page = newPage();
  const stream = await withLiveChannel(page, [message({ id: "100", content: "already here", ...CODER })]);
  await deliver(page, stream, sseMessage(message({ id: "200", content: "typed in the chat app", ...OWN })));
  const arrived = rowWithId(page, "200");
  assert.equal(arrived.getAttribute("data-archived"), "true", "his own message arrived drawn unread");
  await deliver(page, stream, sseMessage(message({ id: "201", content: "the agent's", ...CODER })));
  assert.equal(rowWithId(page, "201").getAttribute("data-archived"), "false", "the agent's message arrived drawn read");
  // The server decided otherwise — he had turned the setting off on another device — and its next
  // answer is the one that stands.
  page.messages = [message({ id: "100", content: "already here", ...CODER }),
    message({ id: "200", content: "typed in the chat app", ...OWN })];
  page.ownDecided.add("200");
  await reReadChannel(page);
  assert.equal(rowWithId(page, "200").getAttribute("data-archived"), "false", "the server's answer did not stand");
  // Sent from here: drawn read as the post is acknowledged, before any read.
  const posted = message({ id: "300", content: "sent from the page", ...OWN });
  page.replyResponse = async () => json(200, { posted });
  await page.el("channel-compose-text").setValue(posted.content);
  await page.el("channel-send").click();
  await page.settle();
  assert.ok(rowWithId(page, "300"), "the sent message was not drawn");
  assert.equal(rowWithId(page, "300").getAttribute("data-archived"), "true", "what he just sent was drawn unread");
  assert.ok(page.ownDecided.has("300"), "the server did not decide what it posted");
});

test("`#536 mark-own-messages-read`: an account only the server's configuration names is drawn as the reader's, and read", async () => {
  // `[owner] user_ids` reached the server's own rules but not the page: such an account was a person here.
  const page = newPage();
  page.ownerAuthorIds = ["U0OLDACCOUNT"];
  await signIn(page);
  await showDiscord(page, [
    message({ id: "1000000000000000001", author: "Ada", author_id: "U0OLDACCOUNT", author_is_bot: false }),
    message({ id: "1000000000000000002", ...CODER }),
  ]);
  assert.equal(whoOf(page, 0), "me", "the configured account is not drawn as the reader's");
  assert.equal(rowState(page, 0).archived, "true", "the configured account's message is not read");
  assert.equal(rowState(page, 1).archived, "false");
});

test("`#536 mark-own-messages-read`: in a thread mixing the reader's messages and the agent's, Main's unread count is exactly the rows still offering Done", async () => {
  // The owner, 2026-10-26: "lots of my messages would seem to be unread based on the status of their
  // icon in the upper-right corner, but the thread card doesn't list any unread." One rule for both.
  const page = newPage();
  const messages = runThread(page, { read: 4, tail: [["own", false], ["agent", false], ["own", false]] });
  await signIn(page);
  await showDiscord(page, messages);
  await pickThread(page, "flat");
  await pickThread(page, "main");
  await page.settle();
  const chip = unreadChip(page, runId(0));
  await pickThread(page, `thread:${RUN_THREAD}`);
  await page.settle();
  const offering = page.el("discord-log").children.filter((li) => {
    const done = doneButton(li);
    return li.getAttribute("data-id") !== runId(0) && li.getAttribute("data-archived") !== "true" &&
      done && !done.disabled;
  }).map((li) => li.getAttribute("data-id"));
  // The agent's answer and the agent's message after it; none of the reader's own.
  assert.deepStrictEqual(offering, [runId(500), runId(502)], "a row of the reader's own still offers Done");
  assert.equal(chip && chip.textContent, `${offering.length} unread`,
    "Main's count of the thread's unread replies disagrees with the rows that offer Done");
});

test("ONE VOICE AT A TIME: tapping twice never leaves two readings talking over each other", async () => {
  // The owner tapped a message twice and heard two copies read over each other. `readAloud` stops
  // whatever is playing and then AWAITS the audio, so a second tap arriving during that await
  // found nothing playing to stop; both fetches built a player, `nowPlaying` kept only the second,
  // and the first was audible with nothing able to pause it.
  const page = newPage();
  await signIn(page);
  const rows = await inReadingMode(page, [message({ id: "1000000000000000001" })]);

  // Both taps land BEFORE either fetch resolves — the race, reproduced rather than described.
  const first = rows[0].dispatch("click", {});
  const second = rows[0].dispatch("click", {});
  await first;
  await second;
  await page.settle();

  const audible = page.players.filter((p) => p.playCount > 0 && !p.paused);
  assert.ok(audible.length <= 1, `${audible.length} readings are audible at once`);
});

test("...and a tap on ANOTHER message never leaves the first one playing", async () => {
  const page = newPage();
  await signIn(page);
  const rows = await inReadingMode(page, [
    message({ id: "1000000000000000001", content: "one" }),
    message({ id: "1000000000000000002", content: "two" }),
  ]);

  const a = rows[0].dispatch("click", {});
  const b = rows[1].dispatch("click", {});
  await a;
  await b;
  await page.settle();

  const audible = page.players.filter((p) => p.playCount > 0 && !p.paused);
  assert.ok(audible.length <= 1, `${audible.length} readings are audible at once`);
  assert.equal(rowState(page, 0).reading, "false", "the first message is still marked as reading");
});

test("the Read control becomes a way OUT once a session is on", async () => {
  const page = newPage();
  await signIn(page);
  await showDiscord(page, [message({ id: "1000000000000000001" })]);

  assert.equal(page.el("read-aloud-label").text(), "Read");
  assert.equal(page.el("read-aloud").getAttribute("data-active"), "false");

  await page.el("read-aloud").click();
  await page.settle();
  // The ACT, not the state: "Reading" left the reader guessing what pressing it would do.
  // `#2003`: the press starts the first message on screen at once, so the
  // way out is Pause on this control with Stop beside it (`#442`).
  assert.equal(page.el("read-aloud-label").text(), "Pause", "the control does not say how to leave");
  assert.equal(page.el("read-aloud-stop").hidden, false, "Stop does not stand beside the started read");
  assert.equal(page.el("read-aloud").getAttribute("data-active"), "true");
  assert.match(
    cssBlock('#control-pane .control-read[data-active="true"]'),
    /--warn/,
    "an active session looks exactly like an inactive one"
  );
});

// --- `#567 pace-stepper`: [-] [100%] [+] in place of the slider ------------------------------------

const paceKey = (node, key) => node.dispatch("keydown", { key, preventDefault() {} });

test("`#567 pace-stepper`: the pace is a box between − and +, ten a step, within 50 to 200, typed or arrowed", async () => {
  const popover = HTML_CODE.slice(HTML_CODE.indexOf('id="speed-popover"'), HTML_CODE.indexOf('id="read-aloud-stop"'));
  assert.ok(popover.includes('id="read-speed-box"'), "the pace popover has no box");
  assert.doesNotMatch(popover, /type="range"/, "the pace slider is still in the popover");
  const page = newPage();
  await signIn(page);
  await showDiscord(page, [message({ id: "1000000000000000001" })]);
  await page.el("read-speed").click();
  await page.settle();
  const box = page.el("read-speed-box");
  assert.equal(box.value, "100%", "the box does not start at 100%");
  assert.equal(page.storage.has("vibe-talk.voice.read-speed"), false, "opening it chose a pace");
  // Tapped into and out of, or Enter on what it shows: nothing is chosen, the voice keeps its own pace.
  await box.dispatch("blur");
  await paceKey(box, "Enter");
  assert.equal(page.storage.has("vibe-talk.voice.read-speed"), false, "leaving the box untouched chose 100%");
  assert.equal(page.el("read-speed-label").text(), "Pace");
  for (let press = 0; press < 3; press += 1) await page.el("read-speed-up").click();
  assert.equal(box.value, "130%");
  assert.equal(page.el("read-speed-label").text(), "130%");
  assert.equal(page.storage.get("vibe-talk.voice.read-speed"), "130", "the pace was not kept where it is synced");
  await page.el("read-speed-down").click();
  assert.equal(box.value, "120%");
  // Typed, with or without the sign, taken on Enter or when the box is left.
  box.value = "95";
  await paceKey(box, "Enter");
  assert.equal(box.value, "95%");
  await page.el("read-speed-up").click();
  assert.equal(box.value, "100%", "+ from 95 did not go to the next step of ten");
  box.value = " 72 % ";
  await box.dispatch("blur");
  assert.equal(box.value, "72%");
  await page.el("read-speed-down").click();
  assert.equal(box.value, "70%", "− from 72 did not go to the step of ten below");
  box.value = "fast";
  await box.dispatch("change");
  assert.equal(box.value, "70%", "a word in the box was taken for a pace");
  // Clamped to what the voices take, and the end's button says so.
  box.value = "1000";
  await box.dispatch("change");
  assert.equal(box.value, "200%", "a four-figure pace was not clamped");
  box.value = "190";
  await box.dispatch("change");
  box.value = "250%";
  await box.dispatch("change");
  assert.equal(box.value, "200%");
  assert.equal(page.el("read-speed-up").disabled, true, "+ is offered past the fastest pace");
  await page.el("read-speed-up").click();
  assert.equal(box.value, "200%");
  // The arrows step it from the box.
  await paceKey(box, "ArrowDown");
  assert.equal(box.value, "190%");
  assert.equal(page.el("read-speed-up").disabled, false);
  box.value = "40";
  await paceKey(box, "Enter");
  assert.equal(box.value, "50%");
  assert.equal(page.el("read-speed-down").disabled, true, "− is offered past the slowest pace");
  await paceKey(box, "ArrowUp");
  assert.equal(box.value, "60%");
  assert.equal(page.storage.get("vibe-talk.voice.read-speed"), "60");
});

test("`#2053 vibe-talk-pace-has-no-effect`: a voice that cannot be paced greys Pace and says why", async () => {
  const page = newPage();
  // The conversational cascade's description: client-config's one word that
  // Pace cannot be honoured (`pacing: null` from the server).
  page.readAloud = { backend: "conversation", label: "Internal voice preview", playback: "audio", local_only: false, pacing: null };
  await signIn(page);
  await showDiscord(page, [message({ id: "1000000000000000001" })]);
  // The button still opens the popover: the reason has to be reachable.
  await page.el("read-speed").click();
  await page.settle();
  assert.equal(page.el("read-speed-down").disabled, true, "− is live with a voice that cannot be paced");
  assert.equal(page.el("read-speed-up").disabled, true, "+ is live with a voice that cannot be paced");
  assert.equal(page.el("read-speed-box").disabled, true, "the pace box is live with a voice that cannot be paced");
  assert.equal(page.el("read-pace-help").text(), "Pace isn't available with this voice.");
  assert.equal(page.el("read-speed").title, "Pace isn't available with this voice");
  assert.equal(page.el("read-speed").getAttribute("aria-label"), "Pace. Pace isn't available with this voice.");
  // The tile itself is muted on the closed bar, and stays tappable: its tap
  // is what opens the reason above, so it is `aria-disabled`, never `disabled`.
  assert.equal(page.el("read-speed").getAttribute("aria-disabled"), "true", "the Pace tile is not muted");
  assert.equal(page.el("read-speed").disabled, false, "the Pace tile was disabled outright; it must still open its popover");
  assert.equal(page.el("read-speed-box").getAttribute("aria-label"), "reading pace. Pace isn't available with this voice");
  // Nothing has been stored: the pace was never the reader's to choose here.
  assert.equal(page.storage.has("vibe-talk.voice.read-speed"), false, "opening Pace stored a pace");
});

test("`#2053 vibe-talk-pace-has-no-effect`: a capable voice keeps Pace live, and the device voice always does", async () => {
  const page = newPage();
  page.readAloud = { backend: "elevenlabs", label: "ElevenLabs", playback: "audio", local_only: false, pacing: { min: 50, max: 200, step: 1, own_max: 200 } };
  await signIn(page);
  await showDiscord(page, [message({ id: "1000000000000000001" })]);
  await page.el("read-speed").click();
  await page.settle();
  assert.equal(page.el("read-speed-box").disabled, false, "a capable voice greys its pace box");
  assert.equal(page.el("read-speed").title, "");
  assert.equal(page.el("read-speed").getAttribute("aria-label"), null);
  assert.equal(page.el("read-speed").getAttribute("aria-disabled"), null, "a capable voice mutes its Pace tile");
  // Switching to the device voice keeps it live: a rate is its own to set.
  page.el("audio-source").click();
  await page.settle();
  assert.equal(page.el("read-speed-box").disabled, false, "the device voice greys its pace box");
});

test("Pace offers only what the voice can say, for every kind of voice and every press and typed number", async () => {
  for (const pacing of [{ min: 50, max: 200, step: 1, own_max: 200 }, { min: 70, max: 120, step: 1, own_max: 120 }, { min: 75, max: 160, step: 25, own_max: 160 }, { min: 80, max: 80, step: 1, own_max: 80 }]) {
    const page = newPage();
    page.readAloud = { backend: "elevenlabs", label: "ElevenLabs", playback: "audio", local_only: false, pacing };
    await signIn(page);
    await showDiscord(page, [message({ id: "1000000000000000001" })]);
    await page.el("read-speed").click();
    await page.settle();
    const box = page.el("read-speed-box");
    const said = JSON.stringify(pacing);
    const valid = () => {
      const pace = Number(box.value.replace("%", ""));
      assert.ok(pace >= pacing.min && pace <= pacing.max && (pace - pacing.min) % pacing.step === 0, `${said}: ${box.value} was offered`);
      return pace;
    };
    for (let typed = 1; typed <= 400; typed += 13) {
      box.value = String(typed);
      await paceKey(box, "Enter");
      valid();
    }
    for (const [button, end] of [["read-speed-up", 1], ["read-speed-down", -1]]) {
      let last = valid();
      let presses = 0;
      while (!page.el(button).disabled) {
        await page.el(button).click();
        const now = valid();
        assert.ok((now - last) * end > 0, `${said}: a press at ${last}% went nowhere`);
        last = now;
        assert.ok(++presses < 60, `${said}: ${button} never ends`);
      }
    }
    assert.match(page.el("read-pace-help").text(), new RegExp(`^This voice reads at ${pacing.min}% to ${pacing.max}%`));
  }
});

/** Pace opened on a voice that speaks up to 120% itself and is sped up to 200%, at `typed`. */
async function pacedAt(typed) {
  const page = newPage();
  page.readAloud = { backend: "elevenlabs", label: "ElevenLabs", playback: "audio", local_only: false,
    pacing: { min: 50, max: 200, step: 1, own_max: 120 } };
  await signIn(page);
  await showDiscord(page, [message({ id: "1000000000000000001" })]);
  await page.el("read-speed").click();
  await page.settle();
  page.el("read-speed-box").value = typed;
  await paceKey(page.el("read-speed-box"), "Enter");
  return page;
}

test("a pace the voice speaks itself is shown as usual", async () => {
  const page = await pacedAt("120");
  assert.equal(page.el("read-speed-box").getAttribute("data-sped-up"), "false");
  assert.equal(page.el("read-speed-label").getAttribute("data-sped-up"), "false");
  assert.equal(page.el("read-speed-sped-up").hidden, true);
});

test("a pace above what the voice speaks itself is marked, in colour and in words", async () => {
  const page = await pacedAt("120");
  await page.el("read-speed-up").click();
  assert.equal(page.el("read-speed-box").value, "130%");
  assert.equal(page.el("read-speed-box").getAttribute("data-sped-up"), "true");
  assert.equal(page.el("read-speed-label").getAttribute("data-sped-up"), "true");
  assert.equal(page.el("read-speed-sped-up").hidden, false);
  assert.equal(page.el("read-speed-sped-up").text(), "Sped up: this voice itself speaks up to 120%.");
  // The device voice speaks every pace itself.
  await page.el("audio-source").click();
  await page.settle();
  assert.equal(page.el("read-speed-box").value, "130%");
  assert.equal(page.el("read-speed-sped-up").hidden, true);
});

test("the pace stops at the fastest that can be made at all", async () => {
  const page = await pacedAt("999");
  assert.equal(page.el("read-speed-box").value, "200%");
  assert.equal(page.el("read-speed-up").disabled, true);
  assert.equal(page.el("read-speed-box").getAttribute("data-sped-up"), "true");
});

test("changing to a voice with a narrower range moves the pace to its nearest and says so", async () => {
  const page = newPage(new Map([["vibe-talk.voice.read-audio-source", "device"], ["vibe-talk.voice.read-speed", "150"]]));
  page.readAloud = { backend: "elevenlabs", label: "ElevenLabs", playback: "audio", local_only: false, pacing: { min: 70, max: 120, step: 1, own_max: 120 } };
  await signIn(page);
  await showDiscord(page, [message({ id: "1000000000000000001" })]);
  assert.equal(page.el("read-speed-box").value, "150%");
  await page.el("audio-source").click();
  await page.settle();
  assert.equal(page.el("read-speed-box").value, "120%");
  assert.equal(page.el("read-speed-up").disabled, true);
  assert.match(page.el("status").text(), /Pace is now 120%: this voice reads at 70% to 120%\./);
});

test("`#567 pace-stepper`: the keyboard the pace box raises leaves its popover and the bar open, and a disabled end gives the focus to the box", async () => {
  const page = newPage();
  await signIn(page);
  await showDiscord(page, [message({ id: "1000000000000000001" })]);
  await page.el("read-speed").click();
  await page.settle();
  await focusOn(page, page.el("read-speed-box"));
  await page.resizeViewport({ visual: 480 });
  assert.equal(page.el("speed-popover").hidden, false, "the keyboard for the pace box closed its popover");
  assert.notEqual(page.documentElement.getAttribute("data-keyboard"), "open",
    "the bars went for a keyboard raised by the pace box");
  // The message box, with the keyboard still up: the page lays out for it as ever.
  await focusOn(page, page.el("channel-compose-text"));
  await page.resizeViewport({ visual: 470 });
  assert.equal(page.documentElement.getAttribute("data-keyboard"), "open");
  assert.equal(page.el("speed-popover").hidden, true);
  // + pressed to the fastest pace, the focus on it: it goes to the box, not the page.
  await page.resizeViewport({ visual: 900 });
  await page.el("read-speed").click();
  await page.settle();
  page.el("read-speed-box").value = "190";
  await page.el("read-speed-box").dispatch("change");
  await focusOn(page, page.el("read-speed-up"));
  await page.el("read-speed-up").click();
  assert.equal(page.el("read-speed-up").disabled, true);
  assert.equal(page.document.activeElement, page.el("read-speed-box"), "the focus fell off the disabled +");
});

test("`#567 pace-stepper`: a pace changed mid-read is taken up at once by the device voice, from the sentence being read", async () => {
  const page = devicePage();
  await signIn(page);
  const sentences = ["The first sentence of the message is here.", "The second sentence of it comes after."];
  const rows = await inReadingMode(page, [message({ id: "1000000000000000001", content: sentences.join(" ") })]);
  await rows[0].dispatch("click", {});
  await page.settle();
  assert.equal(page.deviceSpeech.utterances[0].rate, 1);
  await page.el("read-speed-up").click();
  await page.el("read-speed-up").click();
  // The pace rests, and only then is the sentence said again: once, at the pace it came to.
  assert.equal(page.deviceSpeech.utterances.length, 1, "each press restarted the sentence");
  page.expireTimers(sourceConstant("READ_SPEED_SETTLE_MS"));
  await page.settle();
  assert.equal(page.deviceSpeech.cancellations, 1, "the sentence was not stopped for the new pace");
  // A beat after the cancel, the sentence again.
  page.expireTimers(50);
  await page.settle();
  assert.equal(page.deviceSpeech.utterances.length, 2);
  assert.equal(page.deviceSpeech.utterances[1].text, sentences[0], "the read did not go on from the sentence being read");
  assert.equal(page.deviceSpeech.utterances[1].rate, 1.2);
  page.deviceSpeech.utterances[0].end();
  await page.settle();
  assert.equal(page.deviceSpeech.utterances.length, 2, "the sentence cut off for the new pace ended the read");
});

test("`#567 pace-stepper`: a pace changed mid-read is taken up at once by the cloud voice, the block being read again at the new pace", async () => {
  const page = newPage();
  page.enableStreamedAudio();
  await signIn(page);
  const rows = await inReadingMode(page, [message({ id: "1000000000000000001", content: "Read this at a new pace." })]);
  await rows[0].dispatch("click", {});
  await page.settle();
  const streams = page.audioStreams.length;
  const prepares = page.prepareCalls.length;
  await page.el("read-speed-up").click();
  page.expireTimers(sourceConstant("READ_SPEED_SETTLE_MS"));
  await page.settle();
  assert.ok(page.prepareCalls.slice(prepares).some((asked) => asked.speed === 1.1),
    `nothing was prepared at the new pace: ${JSON.stringify(page.prepareCalls.slice(prepares))}`);
  assert.equal(page.audioStreams.length, streams + 1, "the block was not read again");
});

test("A TAP SHOWS IMMEDIATELY, before anything has been fetched", async () => {
  // The complaint: tap a message, watch nothing happen for seconds. Everything after the tap is
  // remote — this server, then ElevenLabs, then synthesising the whole message — and until this
  // the row changed only when the audio arrived. #95 read-aloud-responsiveness.
  const page = newPage();
  await signIn(page);
  const rows = await inReadingMode(page, [message({ id: "1000000000000000001" })]);

  // Deliberately NOT awaited: this is the state of the world mid-flight, which is the whole point.
  //
  // WHICH MARK depends on which path the tap took, and BOTH are immediate — that is the claim, not
  // the particular attribute. On a PREPARED row there is no flight at all: the URL is already in
  // hand, so the row goes straight to reading rather than pausing at pending. On the fallback path
  // the audio still has to be fetched, and pending is what covers that wait. A test that demanded
  // `pending` specifically would now be asserting that the fast path is slow.
  const inFlight = rows[0].dispatch("click", {});
  const marked = rowState(page, 0);
  assert.ok(
    marked.pending === "true" || marked.reading === "true",
    `the tap left no mark until the audio arrived: ${JSON.stringify(marked)}`
  );
  // The CONTROL is not asserted here. It says "working" only while a read is genuinely in flight,
  // and a prepared tap has no flight — it is already playing, and the control reads "ready" during
  // playback exactly as it always has. The fallback path's flight is covered by the test below.

  await inFlight;
  await page.settle();
  // ...and once it is really speaking, it is no longer merely promised.
  assert.equal(rowState(page, 0).pending, "false", "the row is still pending while it plays");
  assert.equal(rowState(page, 0).reading, "true");
  assert.equal(page.el("read-aloud").getAttribute("data-read-state"), "ready");
});

test("a read that fails says so on the control rather than only in a toast", async () => {
  const page = newPage();
  // THE FALLBACK PATH ON PURPOSE. What is under test is a FETCH failing, and a prepared row does
  // not fetch — it is handed a URL and the failure, if there is one, arrives on the audio element
  // instead. Preparing is disabled so the wait and the refusal this covers still exist.
  page.prepareFails = true;
  await signIn(page);
  page.speakStatus = 503;
  const rows = await inReadingMode(page, [message({ id: "1000000000000000001" })]);

  await rows[0].dispatch("click", {});
  await page.settle();

  assert.equal(page.el("read-aloud").getAttribute("data-read-state"), "failed");
  assert.equal(rowState(page, 0).pending, "false", "the row is stuck looking like it is loading");
  // Leaving the mode clears it: last session's failure must not greet the next one.
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(page.el("read-aloud").getAttribute("data-read-state"), "idle");
});

test("THE SUMMARY NOTE REPORTS WHAT SUMMARISING ACTUALLY COST", async () => {
  // The owner asked for this as an experiment: a round trip to the ElevenLabs agent should beat a
  // full-size model with a harness, and the way to find out is to measure it. The server times
  // each generation and reports `generated_in_ms`; before this the number existed and nothing
  // showed it.
  const page = newPage();
  await signIn(page);
  page.summaryMs = 1200;
  await showDiscord(page, [message({ id: "1000000000000000001", content: "q".repeat(4000) })]);
  await turnSummariesOn(page);
  await page.settle();

  const note = page.el("summary-note").text();
  assert.match(note, /1\.2s/, "the measured round trip is not reported anywhere");
  assert.match(note, /1 measured/, "a median over one sample must say it is over one sample");
});

test("...and a cache hit is not averaged in as instant", async () => {
  // A cache hit and a below-threshold answer both report no time, and absent is NOT zero: neither
  // asked the vendor anything, so neither is evidence about how fast the vendor is. Folding them
  // in as zeroes would report the backend as faster than it is — the wrong direction for a number
  // meant to inform a choice.
  const page = newPage();
  await signIn(page);
  page.summaryMs = null;
  await showDiscord(page, [message({ id: "1000000000000000001", content: "q".repeat(4000) })]);
  await turnSummariesOn(page);
  await page.settle();

  const note = page.el("summary-note").text();
  assert.doesNotMatch(note, /0\.0s/, "an unmeasured summary was averaged in as instant");
  assert.doesNotMatch(note, /measured/, "it claims a measurement it never made");
});

test("THE OWNER'S OWN DISCORD MESSAGES ARE HIS, NOT A STRANGER'S", async () => {
  // Two accounts carry the owner's words: the one this bridge posts as, and the one he types into
  // Discord with himself. The first is free — it is read out of the bot token. The second CANNOT
  // be derived: a bot's account has no relationship to the human reading the channel. So messages
  // he had typed himself came through as a third party, brown and centred, beside his own dictated
  // ones drawn as his.
  const page = newPage();
  page.ownerAuthorId = "777000000000000777";
  await signIn(page);
  await showDiscord(page, [
    message({ id: "1", author: "vibe-talk", author_id: "1000000000000000009", author_is_bot: true }),
    message({ id: "2", author: "the owner", author_id: "777000000000000777", author_is_bot: false }),
    message({ id: "3", author: "alice", author_id: "30", author_is_bot: false }),
  ]);

  assert.equal(whoOf(page, 0), "me", "the bridge's own posts stopped being the owner's");
  assert.equal(whoOf(page, 1), "me", "the owner's own Discord account is drawn as a stranger");
  assert.equal(whoOf(page, 2), "human", "everybody became the owner");
});

test("...and without being told, it says nobody rather than guessing", async () => {
  // There is no derivation to fall back on, and inventing one would paint somebody else's messages
  // as the owner's. Settings can still assign it per account without a restart.
  const page = newPage();
  page.ownerAuthorId = null;
  await signIn(page);
  await showDiscord(page, [
    message({ id: "2", author: "the owner", author_id: "777000000000000777", author_is_bot: false }),
  ]);
  assert.equal(whoOf(page, 0), "human", "an account nobody named was claimed as the owner's");
});

test("CLEAR IS NOT OFFERED OVER THE CHANNEL, because the channel is not ours to clear", async () => {
  const page = newPage();
  await signIn(page);
  await enterVoice(page);
  assert.equal(page.el("clear-view").hidden, false, "Clear left the transcript, where it belongs");

  await showDiscord(page, [message({ id: "1000000000000000001" })]);
  assert.equal(
    page.el("clear-view").hidden,
    true,
    "Clear is offered over a Discord channel, where it either means nothing or means something alarming"
  );

  await enterVoice(page);
  assert.equal(page.el("clear-view").hidden, false, "Clear did not come back with the transcript");
});

test("A SECOND TAP ABORTS A READ THAT HAS NOT STARTED, and takes the highlight with it", async () => {
  // The wait is exactly where a mis-tap is noticed: the message is long, the reader realises they
  // did not want it, and the only thing to do is tap the thing they just tapped. Checking only
  // `nowPlaying` made that start a SECOND read, because nothing was playing yet.
  const page = newPage();
  // THE FALLBACK PATH ON PURPOSE. What is under test is a FETCH failing, and a prepared row does
  // not fetch — it is handed a URL and the failure, if there is one, arrives on the audio element
  // instead. Preparing is disabled so the wait and the refusal this covers still exist.
  page.prepareFails = true;
  await signIn(page);
  const rows = await inReadingMode(page, [message({ id: "1000000000000000001" })]);

  // Not awaited: this is the state mid-flight, which is the only moment the abort exists in.
  const inFlight = rows[0].dispatch("click", {});
  assert.equal(rowState(page, 0).pending, "true", "the tap did not register");

  await rows[0].dispatch("click", {});
  await page.settle();
  assert.equal(rowState(page, 0).pending, "false", "the aborted row is still lit with nothing coming");
  assert.equal(
    page.el("read-aloud").getAttribute("data-read-state"),
    "ready",
    "the control still claims a read is in flight"
  );

  await inFlight;
  await page.settle();
  // The abandoned fetch must not come back and start playing anyway.
  const audible = page.players.filter((p) => p.playCount > 0 && !p.paused);
  assert.equal(audible.length, 0, "the aborted read played after being cancelled");
  assert.equal(rowState(page, 0).reading, "false");
});

test("...and turning the mode off aborts a pending read too", async () => {
  const page = newPage();
  await signIn(page);
  const rows = await inReadingMode(page, [message({ id: "1000000000000000001" })]);

  const inFlight = rows[0].dispatch("click", {});
  await page.el("read-aloud").click();
  await page.settle();
  await inFlight;
  await page.settle();

  assert.equal(rowState(page, 0).pending, "false", "leaving the mode left a row lit");
  const audible = page.players.filter((p) => p.playCount > 0 && !p.paused);
  assert.equal(audible.length, 0, "audio started after the reader left reading mode");
});

test("ASKED-FOR AND BEING-READ LOOK DIFFERENT, and the loud one is actually loud", async () => {
  // The first version of the reading treatment was a 14% ACCENT tint with a one-pixel border, and
  // it was effectively invisible: accent is a blue close in value to the dark surface it sat on,
  // and the coder tile it usually lands on had no side borders then (`#213 row-side-borders` gave
  // it four). Every test passed, because they all asserted the ATTRIBUTE and none of them asserted
  // that the attribute did anything.
  const reading = cssBlock('#discord-log li.discord-message[data-reading="true"]');
  const pending = cssBlock('#discord-log li.discord-message[data-pending="true"]');

  // The event gets the SURFACE: a fill, and a bar, because a hairline in any colour is too thin to
  // find a row by, on four sides as on two.
  assert.match(reading, /background:/, "the row being read has no fill, so it barely shows");
  assert.match(reading, /box-shadow:\s*inset/, "the row being read has only a hairline round it, and no bar");
  assert.match(reading, /--warn/, "the reading row is not the colour of the control that stops it");

  // The promise gets an EDGE, and must not be mistaken for the event.
  assert.match(pending, /outline:/, "the asked-for row has no edge");
  assert.doesNotMatch(pending, /background:/, "a promise is filled in like an event");
  assert.notEqual(reading, pending, "the two states are drawn identically");
});

test("A MESSAGE YOU OPENED STAYS OPEN WHEN THE CHANNEL RE-READS ITSELF", async () => {
  // The reported bug: a long message collapsed itself under the reader, repeatedly, while they
  // were still reading it. The channel re-reads every DISCORD_POLL_MS, `applyNewestPage` rebuilds
  // every row, and a fresh row starts folded. The row being READ ALOUD had a special case for
  // this; every other row was left with it.
  const page = newPage();
  await signIn(page);
  const rows = await showDiscord(page, [
    message({ id: "1000000000000000001", content: "a".repeat(4000) }),
    message({ id: "1000000000000000002", content: "b".repeat(4000) }),
  ]);
  assert.equal(rows[0].getAttribute("data-collapsed"), "true");

  await rows[0].dispatch("click", {});
  assert.equal(row(page, 0).getAttribute("data-collapsed"), "false", "the tap did not open it");

  await reReadChannel(page);

  assert.equal(
    row(page, 0).getAttribute("data-collapsed"),
    "false",
    "the message the reader opened collapsed itself under them"
  );
  // ...and one they never opened is still closed: this restores a choice, it does not open the list.
  assert.equal(row(page, 1).getAttribute("data-collapsed"), "true", "the rebuild opened everything");
});

test("...and folding it again is remembered too, so the poll cannot re-open it", async () => {
  const page = newPage();
  await signIn(page);
  const rows = await showDiscord(page, [message({ id: "1000000000000000001", content: "c".repeat(4000) })]);

  await rows[0].dispatch("click", {});
  await rows[0].dispatch("click", {});
  assert.equal(row(page, 0).getAttribute("data-collapsed"), "true");

  await reReadChannel(page);
  assert.equal(row(page, 0).getAttribute("data-collapsed"), "true", "the poll re-opened a closed message");
});

test("THE BOOKMARK is set from the details sheet too, kept on the server, and drawn as a line above its message", async () => {
  // `#240 reading-bookmark`. Press-and-hold already opens the sheet, so the bookmark lives there as
  // well as on Shift+B and in the ⋯ menu, rather than on a gesture of its own.
  const page = newPage();
  await signIn(page);
  const rows = await showDiscord(page, [
    message({ id: "1000000000000000001" }),
    message({ id: "1000000000000000002" }),
  ]);
  assert.equal(page.el("jump-bookmark").hidden, true, "a way back is offered with nowhere to go");

  await hold(page, rows[1]);
  const keep = rows[1].descendants().find((n) => n.text() === "Bookmark above");
  assert.ok(keep, "the details sheet offers no way to set the bookmark");
  await keep.click();
  await page.settle();

  assert.deepStrictEqual(bookmarkAt(page), { id: "1000000000000000002", place: "above" },
    "the line is not drawn above the message it was set on");
  assert.equal(rowState(page, 0).bookmark, null, "a second row carries the line");
  // The line's word is the separator, and the X beside it is not inside it (`#420 bookmark-clear`).
  const line = bookmarkAt(page, "discord-log", true).children.find((node) => node.className === "bookmark-word");
  assert.equal(line.getAttribute("role"), "separator", "the line is not a separator to a screen reader");
  assert.equal(line.getAttribute("aria-label"), "Bookmark");
  assert.deepStrictEqual(page.bookmarkCalls.map((call) => [call.method, call.body.message_id, call.ifRevision]),
    [["PUT", "1000000000000000002", undefined]], "the bookmark was not kept on the server, unconditionally");
  assert.deepStrictEqual(page.bookmark.anchor && page.bookmark.anchor.message_id, "1000000000000000002");
  assert.equal(page.storage.get("vibe-talk.voice.place-marker"), undefined, "the bookmark went to this browser's storage");
  assert.deepStrictEqual(page.dismissCalls, [], "setting the bookmark marked something Done");
  // The line is on screen, so the chip that goes back to it is not.
  assert.equal(page.el("jump-bookmark").hidden, true, "the chip is offered with the line in view");
  // ...and the sheet, opened again, offers to take it away.
  await hold(page, row(page, 1));
  const remove = row(page, 1).descendants().find((n) => n.text() === "Remove bookmark");
  assert.ok(remove, "the sheet on the message under the line does not offer to take it away");
  await remove.click();
  await page.settle();
  assert.equal(bookmarkAt(page), null, "Remove bookmark left the line");
  assert.equal(page.bookmark.anchor, null);
});

test("...and there is exactly ONE bookmark in a channel: setting it again moves it", async () => {
  const page = newPage();
  await signIn(page);
  const rows = await showDiscord(page, [
    message({ id: "1000000000000000001" }),
    message({ id: "1000000000000000002" }),
  ]);
  await hold(page, rows[0]);
  await rows[0].descendants().find((n) => n.text() === "Bookmark above").click();
  await page.settle();
  await hold(page, row(page, 1));
  await row(page, 1).descendants().find((n) => n.text() === "Bookmark above").click();
  await page.settle();
  assert.equal(rowState(page, 0).bookmark, null, "the old place was kept as well as the new one");
  assert.equal(rowState(page, 1).bookmark, "above");
  assert.equal(page.el("discord-log").children.filter((li) => li.descendants().some((n) => n.className === "bookmark-line")).length,
    1, "two lines are drawn");
});

test("A MESSAGE THAT IS ITSELF A REPLY SAYS SO, with an arrow in the gutter to its left", async () => {
  // The channel already derived the OPPOSITE direction — `data-replied` marks a message somebody
  // answered — and had nothing for "this one is an answer", even though the pointer was already on
  // the row. #97 reply-indicator. That answer was a small glyph by the time, which the owner called
  // useless and asked to be an arrow out of the box's left side: `#204 reply-arrow`.
  const page = newPage();
  await signIn(page);
  await showDiscord(page, [
    message({ id: "1000000000000000001", content: "is the runner wedged?" }),
    message({ id: "1000000000000000002", content: "restarted it", reply_to: "1000000000000000001" }),
  ]);

  assert.equal(rowState(page, 0).isReply, "false", "the question was marked as an answer");
  assert.equal(rowState(page, 1).isReply, "true", "the answer is not marked at all");

  const arrow = replyArrowOf(row(page, 1));
  assert.ok(arrow, "there is no arrow on the reply, only an attribute nobody can see");
  assert.equal(replyArrowOf(row(page, 0)), undefined, "a message that answers nothing grew an arrow");
  // A control, and the FIRST thing in the row: a screen reader meets the way to the question
  // before the answer's own words, and the stylesheet draws it in the gutter, not in the meta line.
  assert.equal(arrow.tagName, "button");
  assert.equal(arrow.getAttribute("type"), "button", "the arrow is not declared a plain button");
  assert.equal(row(page, 1).children[0], arrow, "the arrow is not the first thing in the row");
  // An arrow on its own is announced as "up arrow", or as nothing: it is named for what it DOES.
  assert.equal(arrow.getAttribute("aria-label"), "Jump to the message this answers");
  // The tooltip adds what a second tap does (`#215 reply-coalesce`), where a pointer resting on it
  // can find out; the name stays what one tap does.
  assert.equal(arrow.getAttribute("title"),
    "Jump to the message this answers. Double-tap to gather its whole conversation.");
  // DRAWN, by the stylesheet: a typed glyph looks like whatever the phone's font makes of it.
  assert.equal(arrow.text(), "", "the arrow is a typed glyph again");

  // The old glyph is gone from the meta line. What is left there is words, for a screen reader.
  assert.doesNotMatch(row(page, 1).text(), /↩/, "the tiny glyph the owner called useless is still drawn");
  assert.ok(!row(page, 1).descendants().some((n) => n.hasClass("reply-mark")), "the old mark is still built");
  const said = row(page, 1).descendants().find((n) => n.hasClass("reply-said"));
  assert.ok(said, "a screen reader is no longer told the row is a reply");
  assert.ok(said.hasClass("sr-only"), "the meta line still DRAWS that the row is a reply");
  assert.ok(!row(page, 0).descendants().some((n) => n.hasClass("reply-said")), "every row says it is a reply");
});

test("...and it is correct even when the message it answers is not loaded", async () => {
  // This is why it is worth its own signal rather than being inferred from the list. `data-replied`
  // is DERIVED from what happens to be loaded and misses an answer further back than the window;
  // this pointer is on the message itself.
  const page = newPage();
  await signIn(page);
  await showDiscord(page, [
    message({ id: "1000000000000000002", content: "restarted it", reply_to: "999999999999999999" }),
  ]);
  assert.equal(
    rowState(page, 0).isReply,
    "true",
    "a reply to something outside the window stopped looking like a reply"
  );
});

// --- `#548 cloud-read-failures`: a cloud read the voice fails stops and says why ----------------------

/** `count` samples of digital silence, and of a tone loud enough to be speech. */
const silentPcm = (count) => pcm(...new Array(count).fill(0));
const loudPcm = (count) => pcm(...Array.from({ length: count }, (_, at) => (at % 2 ? 3000 : -3000)));

async function cloudReadPage() {
  const page = newPage();
  page.enableStreamedAudio();
  page.enableDeviceSpeech();
  await signIn(page);
  const rows = await inReadingMode(page, [
    message({ id: "1000000000000000001", author_id: "1000000000000000011", content: "A message the voice will not say." }),
    message({ id: "1000000000000000002", author_id: "1000000000000000012", content: "Another message." }),
  ]);
  return { page, rows };
}

test("`#548 cloud-read-failures`: a cloud read answered with silence stops, says so, reports it, and offers the device voice", async () => {
  const { page, rows } = await cloudReadPage();
  await rows[0].dispatch("click", {});
  await page.settle();
  // What a voice service denied speech access sends: about 0.85 s of zeros, then the end of the turn.
  page.audioStreams[0].controller.bytes(joined(wavHeader(24000, 1), silentPcm(20400)));
  page.audioStreams[0].controller.drop();
  await page.settle();
  assert.match(page.el("error").textContent, /^Cloud voice isn't producing audio: it sent silence/);
  assert.equal(page.el("error-wrap").hidden, false);
  assert.equal(page.el("read-on-device").hidden, false, "the device voice was not offered");
  assert.equal(rowState(page, 0).reading, "false", "the read went on in silence");
  assert.equal(page.el("read-aloud-label").text(), "Stop", "the read is still in progress");
  assert.deepEqual(page.dismissCalls, [], "a message nobody heard was archived");
  assert.deepEqual(page.speechFailureCalls.map((call) => call.failure.reason), ["silent"]);
  assert.match(page.speechFailureCalls[0].failure.detail, /sent silence/);

  // Read with device voice: that message, by the device voice, this once.
  await page.el("read-on-device").click();
  await page.settle();
  assert.deepEqual(page.deviceSpeech.utterances.map((one) => one.text), ["A message the voice will not say."]);
  assert.equal(page.el("read-on-device").hidden, true);
  assert.equal(page.el("error-wrap").hidden, true);
  page.deviceSpeech.utterances[0].end();
  await page.settle();
  assert.deepEqual(page.dismissCalls, [{ messages: ["1000000000000000001"] }], "the device voice's read was not archived");
  // The voice selected is still the cloud's: the next tap streams.
  const streams = page.audioStreams.length;
  await rows[1].dispatch("click", {});
  await page.settle();
  assert.equal(page.audioStreams.length, streams + 1, "Read with device voice changed the selected voice");
  assert.equal(page.deviceSpeech.utterances.length, 1);
});

test("`#548 cloud-read-failures`: no speech within a few seconds stops a cloud read, but a held read waits and a read with speech goes on", async () => {
  const { page, rows } = await cloudReadPage();
  const limit = sourceConstant("READ_NO_SPEECH_MS");
  await rows[0].dispatch("click", {});
  await page.settle();
  // A voice slow to answer is not a voice producing silence: the wait counts from the first audio.
  page.expireTimers(limit);
  await page.settle();
  assert.equal(page.el("error").textContent, "", "a read was stopped before its first audio came");
  page.audioStreams[0].controller.bytes(joined(wavHeader(24000, 1), loudPcm(2400)));
  await page.settle();
  page.expireTimers(limit);
  await page.settle();
  assert.equal(page.el("error").textContent, "", "a read with speech in it was stopped");
  assert.equal(rowState(page, 0).reading, "true");

  // The second message: a header, and a tenth of a second of silence, and then nothing.
  await rows[1].dispatch("click", {});
  await page.settle();
  page.audioStreams.at(-1).controller.bytes(joined(wavHeader(24000, 1), silentPcm(2400)));
  await page.settle();
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(page.el("read-aloud-label").text(), "Resume", "the premise: the read is held");
  page.expireTimers(limit);
  await page.settle();
  assert.equal(page.el("error").textContent, "", "a held read was judged for its silence");
  await page.el("read-aloud").click();
  await page.settle();
  page.expireTimers(limit);
  await page.settle();
  // `#1872 vibe-talk-read-no-audio-retry`: the first silence is tried once more at
  // the same segment, on a fresh ticket, before the read gives up.
  assert.equal(page.el("error").textContent, "", "a first silence was not retried before giving up");
  assert.equal(rowState(page, 1).reading, "true", "the retry is not reading");
  page.audioStreams.at(-1).controller.bytes(joined(wavHeader(24000, 1), silentPcm(2400)));
  await page.settle();
  page.expireTimers(limit);
  await page.settle();
  assert.match(page.el("error").textContent, /^Cloud voice isn't producing audio: no speech came within 4 seconds of its first audio/);
  assert.equal(rowState(page, 1).reading, "false");
  assert.deepEqual(page.speechFailureCalls.map((call) => call.failure.reason), ["no_audio"]);
  assert.deepEqual(page.dismissCalls, []);
});

test("`#548 cloud-read-failures`: a read the voice cut off naming why stops at once with that reason, and one merely dropped is tried again", async () => {
  const { page, rows } = await cloudReadPage();
  await rows[0].dispatch("click", {});
  await page.settle();
  // The private bridge: silent audio, then an error naming the cause, then the socket closed; the
  // server can only cut the response off, and keeps why under the ticket.
  page.ticketFailure = {
    error: "conversation_speech_error",
    detail: "Test agent read-aloud session failed: the agent reported: the speech service denied access " +
      "(ACL TIER:example); no audio was produced (speech_access_denied)",
  };
  page.audioStreams[0].controller.bytes(joined(wavHeader(24000, 1), silentPcm(9600)));
  await page.settle();
  page.audioStreams[0].controller.fail();
  await page.settle();
  // The answer to the question, then what it says.
  await page.settle();
  assert.equal(page.speechFailureLookups.length, 1, "the server was not asked why the read was cut off");
  assert.equal(page.el("error").textContent, "Cloud voice: speech access denied (ACL). The message was not archived.");
  assert.equal(page.audioStreams.length, 1, "a read the voice refused was tried again");
  assert.doesNotMatch(page.el("status").textContent, /trying again/);
  assert.equal(page.el("read-on-device").hidden, false);
  assert.deepEqual(page.speechFailureCalls.map((call) => call.failure.reason), ["refused"]);
  assert.deepEqual(page.dismissCalls, []);

  // The server's own judgement of a turn of silence is said as the silence it is.
  page.ticketFailure = {
    error: "conversation_speech_silent",
    detail: "Test agent answered the read with silence: no speech was produced (conversation_speech_silent)",
  };
  await rows[1].dispatch("click", {});
  await page.settle();
  page.audioStreams.at(-1).controller.bytes(joined(wavHeader(24000, 1), silentPcm(9600)));
  await page.settle();
  page.audioStreams.at(-1).controller.fail();
  await page.settle();
  await page.settle();
  assert.match(page.el("error").textContent, /^Cloud voice isn't producing audio: it sent silence/);
  assert.deepEqual(page.speechFailureCalls.map((call) => call.failure.reason), ["refused", "silent"]);

  // A connection merely dropped: nothing kept, and the read is tried again (`#487`).
  page.ticketFailure = null;
  await rows[1].dispatch("click", {});
  await page.settle();
  page.audioStreams.at(-1).controller.bytes(joined(wavHeader(24000, 1), loudPcm(2400)));
  await page.settle();
  page.audioStreams.at(-1).controller.fail();
  await page.settle();
  await page.settle();
  assert.match(page.el("status").textContent, /cut off; trying again/);
});

test("`#548 cloud-read-failures`: a refused cloud read says the voice's reason in short words", async () => {
  const { page, rows } = await cloudReadPage();
  page.ticketStatus = 502;
  page.ticketRefusal = {
    error: "conversation_speech_error",
    detail: "Test agent read-aloud connection failed: the agent reported: speech access denied (speech_access_denied)",
  };
  await rows[0].dispatch("click", {});
  await page.settle();
  assert.equal(page.el("error").textContent, "Cloud voice: speech access denied (ACL). The message was not archived.");
  assert.equal(page.el("read-on-device").hidden, false);
  assert.deepEqual(page.speechFailureCalls.map((call) => call.failure.reason), ["refused"]);
  // A reason no pattern knows is said as it came.
  page.ticketRefusal = { error: "conversation_speech_error", detail: "the voice is on fire" };
  await rows[1].dispatch("click", {});
  await page.settle();
  assert.equal(page.el("error").textContent, "Cloud voice: the voice is on fire. The message was not archived.");
});

// --- `#487 read-aloud-recovery`: a read whose server went away ---------------------------------------

test("A READ CUT OFF BY A RESTART prepares again and carries on from the block it was on", async () => {
  // The owner, 2026-10-23: a read died part-way when the server restarted under it, and tapping again
  // did nothing. A restarted server has forgotten every ticket: the page prepares again and goes on.
  const { page, rows } = await blockedRead();
  await rows[0].dispatch("click", {});
  await page.settle();
  await page.el("read-next").click();
  await page.settle();
  assert.equal(page.el("read-steer-count").text(), "2 of 3", "the premise: the read is not on its second block");
  const before = page.prepareCalls.length;
  page.audioStreams.at(-1).controller.bytes(joined(wavHeader(1000, 1), pcm(0x2000, 0x2000)));
  await page.settle();
  // The server goes away: the block being heard is cut off, and its ticket is gone with it.
  page.speechTicketSuffix = "-after-restart";
  page.audioStreams.at(-2).controller.fail();
  await page.settle();
  assert.match(page.el("status").textContent, /cut off; trying again/);
  assert.equal(rowState(page, 0).pending, "true", "the row does not say its read is coming back");
  // `scrubber-full-width`: the strip, and a phone's layout for it, stay up through the wait.
  assert.equal(page.el("read-steer").hidden, false, "the strip went for the wait to try again");
  assert.equal(page.el("read-steer-count").text(), "2 of 3");
  assert.deepStrictEqual([page.el("read-react").hidden, page.el("read-react").disabled], [false, true],
    "`#828`: React left the row, or can be pressed, through the wait to try again");
  assert.equal(readStrip(page), "playing", "the playback layout dropped for the wait to try again");
  assert.equal(page.expireTimers(SPEECH_PIECES.READ_RECOVERY_WAITS_MS[0]), 1, "nothing waited to try again");
  await page.settle();
  assert.ok(page.prepareCalls.slice(before).some((call) => (call.ids || []).includes(BLOCKED_ID)),
    "the read went on without preparing again");
  const resumed = page.audioStreams.at(-1);
  assert.match(resumed.url, /-after-restart\?/, `the read went on from a ticket minted before the restart: ${resumed.url}`);
  assert.equal(blockOf(resumed.url), "1", "the read did not go on from the block it was cut off in");
  assert.equal(page.el("read-steer-count").text(), "2 of 3");
});

test("a recovered retry is reported recovered, under the failure it answered (#2056)", async () => {
  // `#2056 vibe-talk-reader-retry-and-error-telemetry`: the server's counters
  // learn that a cut-off read was retried and the retry played, so error
  // rates say what was fixed by retrying and what was not.
  const { page, rows } = await blockedRead();
  await rows[0].dispatch("click", {});
  await page.settle();
  page.audioStreams[0].controller.fail();
  await page.settle();
  assert.match(page.el("status").textContent, /cut off; trying again/);
  assert.equal(page.expireTimers(SPEECH_PIECES.READ_RECOVERY_WAITS_MS[0]), 1);
  await page.settle();
  const resumed = page.audioStreams.at(-1);
  resumed.controller.bytes(joined(wavHeader(1000, 1), pcm(0x2000, 0x2000)));
  await page.settle();
  // The resumed part announces `playing` on the audio clock: let it arrive.
  await passTime(page, 5000);
  await page.settle();
  const recovered = page.speechFailureCalls.filter((call) => call.failure.outcome === "recovered");
  assert.equal(recovered.length, 1, "the recovered retry was not reported, or was reported twice");
  assert.equal(recovered[0].failure.reason, "lost");
  assert.equal(recovered[0].failure.retried, true);
  assert.equal(recovered[0].failure.recoverable, true);
});

test("a read that gives up after its tries reports gave_up, and says so where the reader can see it (#2056)", async () => {
  const { page, rows } = await blockedRead();
  page.ticketStatus = 404;
  await rows[0].dispatch("click", {});
  await page.settle();
  for (const wait of SPEECH_PIECES.READ_RECOVERY_WAITS_MS) {
    assert.equal(page.expireTimers(wait), 1);
    await page.settle();
  }
  // The reader is told, once, in short words: the standing failure notice.
  assert.match(page.el("status").textContent, /Cloud voice: the connection to it kept dropping\./);
  const gaveUp = page.speechFailureCalls.filter((call) => call.failure.outcome === "gave_up");
  assert.equal(gaveUp.length, 1, "the give-up was not reported exactly once");
  assert.equal(gaveUp.at(-1).failure.reason, "lost");
  assert.equal(gaveUp.at(-1).failure.recoverable, true);
});

test("a deliberate stop is never retried and never reported as a failure (#2056)", async () => {
  const { page, rows } = await blockedRead();
  await rows[0].dispatch("click", {});
  await page.settle();
  page.audioStreams[0].controller.bytes(joined(wavHeader(1000, 1), pcm(0x2000, 0x2000)));
  await page.settle();
  const asked = page.audioStreams.length;
  // The reader stops the read themselves: a tap on the row being read.
  await rows[0].dispatch("click", {});
  await page.settle();
  page.expireTimers(60_000);
  await page.settle();
  assert.equal(page.audioStreams.length, asked, "a stopped read was tried again");
  assert.equal(page.speechFailureCalls.length, 0, "a deliberate stop was reported as a failure");
});

test("a tap after a read that could not be played prepares again, rather than playing another dead URL", async () => {
  const page = newPage();
  page.enableStreamedAudio();
  await signIn(page);
  const rows = await inReadingMode(page, [
    message({ id: "1000000000000000001", author_id: "1000000000000000011", content: "first" }),
    message({ id: "1000000000000000002", author_id: "1000000000000000012", content: "second" }),
  ]);
  // Both rows prepared before the server restarts; every try at the first then finds it gone.
  page.ticketStatus = 404;
  await rows[0].dispatch("click", {});
  await page.settle();
  for (const wait of SPEECH_PIECES.READ_RECOVERY_WAITS_MS) {
    assert.equal(page.expireTimers(wait), 1);
    await page.settle();
  }
  assert.match(page.el("status").textContent, /Cloud voice: the connection to it kept dropping\./);
  // The server is back. A tap on the other row asks for a fresh ticket first.
  page.ticketStatus = 200;
  page.speechTicketSuffix = "-fresh";
  const before = page.prepareCalls.length;
  await rows[1].dispatch("click", {});
  await page.settle();
  assert.ok(page.prepareCalls.slice(before).some((call) => (call.ids || []).includes("1000000000000000002")),
    "the tap played the ticket prepared before the server restarted");
  assert.match(page.audioStreams.at(-1).url, /-fresh\?/);
});

test("a read stopped while it waits to start again gives back the media keys it held", async () => {
  // From review: the wait keeps the media session as a jump does; a stop then found nothing playing and
  // left the lock screen's controls claimed.
  const { page, rows } = await blockedRead({ mediaSession: true });
  await rows[0].dispatch("click", {});
  await page.settle();
  assert.equal(page.mediaSession.playbackState, "playing", "the premise: the read holds the media session");
  page.audioStreams[0].controller.fail();
  await page.settle();
  assert.match(page.el("status").textContent, /cut off; trying again/);
  await page.el("discord-log").children[0].dispatch("click", {});
  await page.settle();
  assert.equal(page.mediaSession.playbackState, "none", "the stopped read kept the media session");
  assert.equal(page.mediaSession.handlers.pause, null, "the stopped read left its media keys bound");
});

test("a tap during the wait to try again is the reader's own: the try leaves it alone", async () => {
  const { page, rows } = await blockedRead();
  await rows[0].dispatch("click", {});
  await page.settle();
  page.audioStreams[0].controller.fail();
  await page.settle();
  assert.match(page.el("status").textContent, /cut off; trying again/);
  assert.equal(page.el("read-steer").hidden, false, "the premise: the strip is held through the wait");
  // A tap on the row whose read is coming back stops it, as a tap on a row being read does.
  await page.el("discord-log").children[0].dispatch("click", {});
  await page.settle();
  // `scrubber-full-width`: and the strip held through the wait goes with it.
  assert.equal(page.el("read-steer").hidden, true, "the strip held through the wait outlived the stop");
  assert.equal(readStrip(page), null, "the playback layout outlived the stop during the wait");
  const asked = page.audioStreams.length;
  page.expireTimers(10_000);
  await page.settle();
  assert.equal(page.audioStreams.length, asked, "the try started a read the reader had stopped");
  assert.equal(rowState(page, 0).pending, "false");
});

test("a streamed read that ENDS PART-WAY through a sample did not arrive whole, and archives nothing", async () => {
  // `#50 stream-trailing-byte`. A frame is two bytes a channel; a body that stops inside one was
  // cut short, or its length disagrees with its format, whatever the transport said about the end.
  const endings = [
    // Samples loud enough to be speech: a part that is all silence is refused (`#540`, below).
    ["whole stereo frames", 2, pcm(1000, 2000, 3000, 4000), true],
    ["an odd trailing byte", 1, joined(pcm(1000, 2000, 3000), new Uint8Array([7])), false],
    ["half a stereo frame", 2, pcm(1000, 2000, 3000, 4000, 5000), false],
    ["a stereo frame short by one byte", 2, joined(pcm(1000, 2000, 3000, 4000, 5000), new Uint8Array([7])), false],
  ];
  for (const [ending, channels, samples, whole] of endings) {
    const page = newPage();
    page.enableStreamedAudio();
    await signIn(page);
    const rows = await inReadingMode(page, [message({ id: "1000000000000000001" })]);
    await rows[0].dispatch("click", {});
    await page.settle();
    page.audioStreams[0].controller.bytes(joined(wavHeader(24000, channels), samples));
    await page.settle();
    page.audioStreams[0].controller.drop();
    await page.settle();
    for (const source of page.audio.sources) source.onended();
    await page.settle();
    if (whole) {
      assert.deepEqual(page.dismissCalls, [{ messages: ["1000000000000000001"] }], `${ending} was not archived`);
      continue;
    }
    // `#1872 vibe-talk-read-no-audio-retry`: a truncated body is tried once more at
    // the same segment first; only the second truncated body gives up.
    assert.equal(page.audioStreams.length, 2, `${ending} was not retried`);
    assert.doesNotMatch(page.el("status").textContent, /could not play/, `${ending} gave up on the first try`);
    page.audioStreams.at(-1).controller.bytes(joined(wavHeader(24000, channels), samples));
    await page.settle();
    page.audioStreams.at(-1).controller.drop();
    await page.settle();
    for (const source of page.audio.sources) source.onended();
    await page.settle();
    assert.equal(page.audio.sources.at(-1).halted, true, `${ending} played on`);
    assert.match(page.el("status").textContent, /Cloud voice: it could not play this message\./, `${ending} passed as a clean end`);
    assert.equal(rowState(page, 0).reading, "false", `${ending} left the row looking like it is speaking`);
    assert.deepEqual(page.dismissCalls, [], `${ending} was archived as heard`);
  }
});

test("a streamed part that arrives whole with no speech in it stops the read, says so, and archives nothing", async () => {
  // `#540 read-aloud-desktop`. A voice that answered with silence: the page used to step on through every
  // block in silence and then archive the message as heard.
  const page = newPage();
  page.enableStreamedAudio();
  await signIn(page);
  const rows = await inReadingMode(page, [message({ id: "1000000000000000001" })]);
  await rows[0].dispatch("click", {});
  await page.settle();
  page.audioStreams[0].controller.bytes(joined(wavHeader(24000, 1), pcm(0, 3, -2, 0)));
  await page.settle();
  page.audioStreams[0].controller.drop();
  await page.settle();
  assert.match(page.el("status").textContent, /sent silence/, "the reader was not told the voice was silent");
  assert.match(page.el("error").textContent, /sent silence/);
  assert.equal(page.audio.sources[0].halted, true, "the silent part played on");
  assert.equal(rowState(page, 0).reading, "false", "the row still looks like it is speaking");
  for (const source of page.audio.sources) source.onended();
  await page.settle();
  assert.deepEqual(page.dismissCalls, [], "a message read in silence was archived as heard");
});

test("a streamed COMBINED row fetches its next part on the first part's audio and plays it after", async () => {
  const page = newPage();
  page.enableStreamedAudio();
  await signIn(page);
  const rows = await inReadingMode(page, splitPost());

  await rows[0].dispatch("click", {});
  await page.settle();
  assert.equal(page.audioStreams.length, 1, "the second part was requested before the first had audio");
  const audio = page.audio;
  page.audioStreams[0].controller.bytes(joined(wavHeader(24000, 1), pcm(1000, 2000)));
  await page.settle();
  assert.equal(page.audioStreams.length, 2, "the second part was never requested");
  const selection = (url) => new URL(url, "http://page").searchParams.get("selection");
  assert.equal(selection(page.audioStreams[1].url), selection(page.audioStreams[0].url));

  page.audioStreams[1].controller.bytes(joined(wavHeader(24000, 1), pcm(3000, 4000)));
  await page.settle();
  // One part's speech so far (plus its cold-start pre-roll silence, `#1800`): the second part's
  // speech is not scheduled until the first has all arrived.
  assert.equal(audio.sources.filter((source) => source.buffer.getChannelData(0)[0] !== 0).length, 1,
    "both parts played over each other");

  page.audioStreams[0].controller.drop();
  await page.settle();
  // The first part's speech and its pre-roll silence both end (`#1800`).
  for (const source of audio.sources) source.onended();
  await page.settle();
  const spoken = audio.sources.filter((source) => source.buffer.getChannelData(0)[0] !== 0);
  assert.equal(spoken.length, 2, "the second part never followed the first");
  assert.deepEqual([...spoken[1].buffer.getChannelData(0)], [3000 / 0x8000, 4000 / 0x8000]);
  assert.deepEqual(page.dismissCalls, [], "the row was filed away with half of it unheard");

  page.audioStreams[1].controller.drop();
  await page.settle();
  spoken[1].onended();
  await page.settle();
  assert.deepEqual(page.dismissCalls, [
    { messages: ["1000000000000000001", "1000000000000000002"] },
  ]);
});

test("leaving Read aborts a streamed read and lets the audio output go, until the next tap", async () => {
  const page = newPage();
  page.enableStreamedAudio();
  await signIn(page);
  const rows = await inReadingMode(page, [message({ id: "1000000000000000001" })]);

  await rows[0].dispatch("click", {});
  await page.settle();
  const audio = page.audio;
  assert.equal(audio.state, "running");
  // `#434 read-aloud-pause`: the Read button first PAUSES a playing read — the response is held,
  // not aborted — and stopping the read (a tap on its row) and then leaving aborts it as before.
  await readButton(page).click();
  await page.settle();
  assert.equal(page.audioStreams[0].options.signal.aborted, false, "pausing aborted the response it only meant to hold");
  assert.equal(audio.state, "suspended", "the pause did not stop the audio clock");
  await rows[0].dispatch("click", {});
  await page.settle();
  await readButton(page).click();
  await page.settle();
  assert.equal(page.audioStreams[0].options.signal.aborted, true, "the response outlived the mode");
  assert.equal(audio.state, "suspended", "the audio output was held open with nothing to read");

  await readButton(page).click();
  await page.settle();
  await rows[0].dispatch("click", {});
  await page.settle();
  assert.equal(audio.state, "running", "the next tap did not wake the audio back up");
  assert.equal(page.audioStreams.length, 2);
});

test("...and stopping a combined read part-way releases EVERY audio URL it fetched", async () => {
  const page = newPage();
  page.prepareFails = true; // This test owns the blob-URL lifecycle, not prepared streaming URLs.
  await signIn(page);
  const rows = await inReadingMode(page, splitPost());

  await rows[0].dispatch("click", {});
  await page.settle();
  await rows[0].dispatch("click", {});
  await page.settle();

  assert.equal(page.players[0].paused, true, "a second tap did not stop the audio");
  assert.equal(
    page.revokedUrls.length,
    2,
    "the part that was fetched but never reached was leaked"
  );
  assert.deepEqual(page.dismissCalls, [], "stopping halfway filed the row away");
});

test("COMBINING IS ON BY DEFAULT, and the switch redraws the rows without re-reading the channel", async () => {
  const page = newPage();
  await signIn(page);
  assert.equal(page.el("combine-messages").checked, true, "the default is not on");
  const rows = await showDiscord(page, splitPost());
  assert.equal(rows.length, 1);
  const reads = page.pageReads;

  await page.el("combine-messages").setChecked(false);
  await page.settle();

  const raw = page.el("discord-log").children;
  assert.equal(raw.length, 2, "turning it off did not put the raw Discord rows back");
  assert.deepEqual(shownIds(page), ["1000000000000000001", "1000000000000000002"]);
  assert.equal(page.pageReads, reads, "flipping a display switch cost a round trip to the server");
  assert.equal(page.storage.get("vibe-talk.voice.combine"), "0", "the choice was not kept");

  await page.el("combine-messages").setChecked(true);
  await page.settle();
  assert.equal(page.el("discord-log").children.length, 1, "turning it back on did not re-combine");

  // ...and the choice survives a reload, which is what makes it a setting rather than a mode.
  await page.el("combine-messages").setChecked(false);
  const again = reloadWith(page.storage, splitPost());
  await signIn(again);
  assert.equal(again.el("combine-messages").checked, false, "the switch came back on by itself");
  assert.equal((await reopenedChannel(again)).length, 2, "the rows combined anyway");
});

test("A MESSAGE ARRIVING SECONDS AFTER THE LAST JOINS ITS ROW, without moving the reader", async () => {
  // The live half. Split posts arrive over the stream far more often than they are first seen in a
  // poll, so an appender that could not join would leave exactly the pair this feature is for as
  // two rows until something else happened to redraw them.
  const page = newPage();
  const channel = tallChannel();
  const stream = await withLiveChannel(page, channel);
  const area = page.el("scroll-area");
  const parked = parkMidway(page);
  assert.ok(parked > 0, "the fixture is not tall enough to have a place to lose");
  const before = page.el("discord-log").children.length;

  const previous = channel[channel.length - 1];
  const overflow = message({
    id: "9000000000000000001",
    content: "and the rest of that sentence.",
    timestamp: new Date(Date.parse(previous.timestamp) + 1500).toISOString(),
  });
  await deliver(page, stream, sseMessage(overflow));

  const rows = page.el("discord-log").children;
  assert.equal(rows.length, before, "the trailing half arrived as a row of its own");
  const last = rows[rows.length - 1];
  assert.match(last.text(), /and the rest of that sentence/, "the arriving text is not on screen");
  assert.equal(
    last.getAttribute("data-ids").split(" ").includes("9000000000000000001"),
    true,
    "the row it joined does not admit to holding it"
  );
  // "New events, new messages. None of that should move our place."
  assert.equal(area.scrollTop, parked, "a message joining a row dragged the reader");
  assert.equal(page.el("jump-newest").hidden, false, "nothing said a message had arrived");

  // ...and the same message arriving twice does not double it, even though the row it belongs to
  // is not filed under its id.
  await deliver(page, stream, sseMessage(overflow));
  assert.equal(page.el("discord-log").children.length, before, "a combined message arrived twice");
  // ...and it is not silently absorbed into the same row a SECOND time, which is what a dedupe
  // that only compared row identities would do: the row count would not move and the text would
  // simply be there twice.
  const everyId = [...page.el("discord-log").children].flatMap((li) =>
    li.getAttribute("data-ids").split(" ")
  );
  assert.equal(
    everyId.filter((one) => one === "9000000000000000001").length,
    1,
    "the arriving message was combined into the row twice"
  );
});

test("THE BOOKMARK DOES NOT SLIDE PAST A ROW THAT IS ONLY HALF DEALT WITH, and names a real message", async () => {
  // `#240 reading-bookmark`. A combined row with one message still outstanding is still something to
  // deal with, so a read that finds half of it Done moves nothing — reads never move the bookmark —
  // and the line is anchored to the row's FIRST real message, never to an id this page made up.
  const page = newPage();
  await signIn(page);
  const later = message({
    id: "1000000000000000003",
    content: "a separate thing entirely",
    timestamp: "2026-08-19T04:40:00.000Z",
  });
  const rows = await showDiscord(page, [...splitPost(), later]);
  assert.equal(rows.length, 2, "the fixture is not exercising a combined row");
  await hold(page, rows[0]);
  await rows[0].descendants().find((n) => n.text() === "Bookmark above").click();
  await page.settle();
  assert.equal(page.bookmarkCalls[0].body.message_id, "1000000000000000001", "the bookmark is not a real message id");

  page.dealtWith.add("1000000000000000001");
  await reReadChannel(page);
  assert.equal(rowState(page, 0).bookmark, "above", "the line stepped over a row still half to do");
  assert.equal(rowState(page, 1).bookmark, null);

  // The row's own Done archives what is left of it, and only then does the line slide on.
  await doneButton(row(page, 0)).click();
  await page.settle();
  assert.equal(rowState(page, 1).bookmark, "above", "the line never followed the reader down");
  assert.equal(page.bookmark.anchor.message_id, "1000000000000000003");
});

test("PRESS AND HOLD ON A COMBINED ROW NAMES EVERY ID IT IS SHOWING", async () => {
  // The sheet is the answer to "does that message really exist", and this view exists because the
  // agent has described messages that did not. A combined row naming only its first constituent
  // makes the second unreachable by exactly the affordance built to reach it.
  const page = newPage();
  await signIn(page);
  const rows = await showDiscord(page, splitPost());

  await hold(page, rows[0]);

  const shown = rows[0].descendants().find((n) => n.className === "msg-id");
  assert.ok(shown, "the details sheet does not name an id at all");
  assert.match(shown.text(), /1000000000000000001/);
  assert.match(shown.text(), /1000000000000000002/, "the trailing half of the row is unnamed");
});

test("a message COMBINED INTO A ROW still dims the question it answered", async () => {
  // `data-replied` is a census over every reply pointer in the list. Reading only each row's
  // identity would quietly stop dimming a question whose answer happened to be combined.
  const page = newPage();
  await signIn(page);
  const rows = await showDiscord(page, [
    message({
      id: "1000000000000000001",
      author: "alice",
      author_id: "30",
      author_is_bot: false,
      content: "is the runner wedged?",
      timestamp: "2026-08-19T04:31:00.000Z",
    }),
    message({
      id: "1000000000000000002",
      content: "yes — I restarted it and it is",
      timestamp: "2026-08-19T04:35:00.000Z",
    }),
    message({
      id: "1000000000000000003",
      content: "back up now.",
      reply_to: "1000000000000000001",
      timestamp: "2026-08-19T04:35:01.000Z",
    }),
  ]);

  assert.equal(rows.length, 2, "the fixture is not exercising a combined answer");
  assert.equal(
    rowState(page, 0).replied,
    "true",
    "the question stopped being dimmed because its answer was combined into a row"
  );
});

test("a row is FOLDED on its combined length, and stays open across the poll", async () => {
  // Two halves each comfortably short enough to need no fold, whose combination is a wall of text.
  // Deciding foldability on the first alone leaves the reader with the row this feature exists to
  // prevent: everything, unclamped, on every line of the list.
  const page = newPage();
  await signIn(page);
  const half = "a sentence about the overnight run. ".repeat(
    Math.ceil(COLLAPSE_OVER_CHARS / 2 / 36)
  );
  assert.ok(half.length <= COLLAPSE_OVER_CHARS, "each half is long enough to fold on its own");
  assert.ok(half.length * 2 > COLLAPSE_OVER_CHARS, "the two halves together are not long enough");
  const rows = await showDiscord(
    page,
    splitPost({ content: `first: ${half}` }, { content: `second: ${half}` })
  );

  assert.equal(rows.length, 1);
  assert.ok(foldButton(rows[0]), "a combined wall of text got no fold control");
  assert.equal(rows[0].getAttribute("data-collapsed"), "true", "it arrived open");

  await rows[0].dispatch("click", {});
  assert.equal(row(page, 0).getAttribute("data-collapsed"), "false", "the tap did not open it");
  await reReadChannel(page);
  assert.equal(
    row(page, 0).getAttribute("data-collapsed"),
    "false",
    "the poll folded the combined row under the reader"
  );
});

test("NO ID THIS PAGE INVENTED EVER REACHES THE SERVER OR THE STORE", async () => {
  // The whole posture of the feature in one assertion. Combining is a rendering decision; the
  // model underneath stays one-to-one with Discord, so every id on the wire and every id written
  // down has to be one Discord really issued.
  const page = newPage();
  await signIn(page);
  const real = new Set(["1000000000000000001", "1000000000000000002"]);
  const rows = await inReadingMode(page, splitPost());

  // FIRST, while the row is still outstanding: the bookmark legitimately slides on past a row read
  // to its end, so what was set is read back before the read-aloud. `#240 reading-bookmark`.
  await hold(page, rows[0]);
  await rows[0].descendants().find((n) => n.text() === "Bookmark above").click();
  await page.settle();
  assert.equal(page.bookmarkCalls[0].body.message_id, "1000000000000000001", "a combined id was sent as the bookmark");

  // A press-and-hold ends in a `pointerup` and the browser fires a `click` behind it, which the
  // page swallows so the gesture is not also read as a tap. So the first click here is that one.
  await row(page, 0).dispatch("click", {});
  await row(page, 0).dispatch("click", {});
  await page.settle();
  await page.players[0].end();
  await page.players[1].end();
  await page.settle();
  await replyButton(row(page, 0)).click();
  page.el("reply-text").value = "noted";
  await page.el("reply-send").click();
  await page.settle();

  const sent = [
    ...page.speakCalls,
    ...page.prepareCalls.flatMap((call) => call.ids),
    ...page.dismissCalls.flatMap((call) => call.messages || []),
    ...page.repliesPosted.map((call) => call.body.reply_to),
    ...page.bookmarkCalls.filter((call) => call.body).map((call) => call.body.message_id),
  ];
  assert.ok(sent.length >= 5, `nothing was exercised: ${JSON.stringify(sent)}`);
  for (const id of sent) {
    assert.ok(real.has(String(id)), `the page sent ${id}, which is not a Discord message id`);
  }
});

test("linked conversation sources stay in the channel picker when thread timelines are off", async () => {
  const page = newPage();
  const first = { id: "1110000000000000101", label: "first linked conversation", writable: false,
    added: true };
  const second = { id: "1110000000000000102", label: "second linked conversation", writable: false,
    added: true };
  page.channels = [first, second];
  page.threadingSupported = false;
  // This is the misleading child projection from the reported failure. It must not replace the
  // two registered sources merely because one source's history contains thread metadata.
  page.threads = [{ id: "opaque-unrelated-child", title: "unrelated thread", reply_count: 1 }];
  const reads = [];
  page.channelPage = async (path) => {
    reads.push(String(path));
    const selected = page.channels.find((channel) => String(path).includes(channel.id));
    return json(200, { channel: selected, messages: [] });
  };

  await signIn(page);
  await showDiscord(page, []);
  assert.deepStrictEqual(
    optionText(page, "discord-channel"),
    [first.label, second.label],
    "an unrelated child thread displaced the registered source choices"
  );
  assert.equal(page.el("channel-view-tabs").hidden, true, "disabled child timelines became a menu");
  // The picker stays on the bar, inert, offering only Main: there is nothing else to choose.
  assert.deepStrictEqual(threadOptions(page), [["main", "Main"]]);
  assert.equal(page.el("thread-select").disabled, true, "a channel without threads offered thread choices");
  assert.equal(page.el("thread-list").hidden, true, "an unrelated child thread became visible");
  assert.deepStrictEqual(page.timelineCalls, [], "the disabled timeline API was queried");
  assert.match(reads.at(-1), new RegExp(first.id), "the first source was not read as an app channel");

  page.el("discord-channel").value = second.id;
  await page.el("discord-channel").dispatch("change");
  await page.settle();
  assert.match(reads.at(-1), new RegExp(second.id), "the second source was not independently readable");
  assert.deepStrictEqual(optionText(page, "discord-channel"), [first.label, second.label]);
  assert.deepStrictEqual(page.timelineCalls, []);
});

test("each channel uses its own provider's capabilities in a multi-provider deployment", async () => {
  // One bridge without threads and one Slack-like provider with them. The deployment-wide flag says
  // "some provider has threads"; the channel without them must still be read as a flat history,
  // and the threaded one as a timeline, whichever was selected first.
  const page = newPage();
  const space = { id: "1110000000000000201", label: "chat space", writable: false, provider: "gchat" };
  const team = { id: "C0123ABCDE", label: "slack team", writable: true, provider: "slack" };
  page.channels = [space, team];
  page.threadingSupported = true;
  page.selfAuthorId = null;
  page.providers = [
    { key: "gchat", name: "Google Chat", threading_supported: false, live_delivery: "push",
      live_poll_seconds: 0, channel_registration_supported: true, channel_discovery_supported: false,
      upstream_read_mark_supported: true, self_author_id: "900000000000000001", owner_author_id: null },
    { key: "slack", name: "Slack", threading_supported: true, live_delivery: "poll",
      live_poll_seconds: 15, channel_registration_supported: true, channel_discovery_supported: true,
      upstream_read_mark_supported: false, self_author_id: "U0SELF0001", owner_author_id: "U0OWNER001" },
  ];
  const reads = [];
  page.channelPage = async (path) => {
    reads.push(String(path));
    return json(200, { channel: space, messages: [] });
  };

  await signIn(page);
  await showDiscord(page, []);
  assert.deepStrictEqual(page.timelineCalls, [], "the provider without threads was read as a timeline");
  assert.match(reads.at(-1) || "", new RegExp(space.id));
  assert.match(page.el("live-state").textContent, /adapter push/);

  page.el("discord-channel").value = team.id;
  await page.el("discord-channel").dispatch("change");
  await page.settle();
  assert.equal(page.timelineCalls.length, 1, "the threaded provider's channel was not read as a timeline");
  assert.match(page.timelineCalls[0], new RegExp(team.id));
  assert.match(page.el("live-state").textContent, /every 15 seconds/);
});

test("thread views show roots in Main and the bar's selector offers Main, All, and each thread", async () => {
  const page = await threadPage();
  // `#1781`: sign-in read the channel once, landing on it; what follows counts from there.
  const callsAtOpen = page.timelineCalls.length;
  const readsAtOpen = page.pageReads;
  // `#189 restore-ui-state`: a channel whose provider has threads opens in All, read as All.
  assert.equal(page.el("thread-select").value, "flat", "a threaded channel did not open in All");
  assert.deepStrictEqual(shownIds(page), ["200", "201", "202", "203", "204"]);
  assert.match(page.timelineCalls[0], /view=flat/);
  await pickThread(page, "main");
  assert.equal(page.el("channel-view-tabs").hidden, true, "the tabs over the list came back");
  const offered = threadOptions(page);
  // `#281 view-keys`: the thread list after them, the third view; two columns only on a desk wide enough.
  assert.deepStrictEqual(offered.slice(0, 3), [["main", "Main"], ["flat", "All"], ["threads", "Thread list"]]);
  assert.deepStrictEqual(offered[3], ["transcripts", "Transcripts"]);
  assert.deepStrictEqual(offered.slice(4).map(([value]) => value).sort(),
    ["thread:spaces/A/threads/another", "thread:spaces/A/threads/one & two"]);
  // Age · replies · a short prefix of its first message, so a phone's large picker stays readable.
  // The age is on `briefAge`'s one scale (`#194 thread-picker-polish`): now, 5m, 23h, 1d18h, 12d, 6w, 2y.
  assert.ok(offered.some(([, label]) => /^(now|\d+[mhdwy]|\d+d\d+h) · 1 · first thread root$/.test(label)),
    `a thread was not named by age, replies and its root: ${JSON.stringify(offered)}`);
  assert.equal(page.el("thread-select").value, "main");
  assert.deepEqual(page.el("discord-log").children.map((row) => row.getAttribute("data-id")), ["200", "201", "203"]);
  assert.equal(threadButton(page.el("discord-log").children[1]).textContent, "1 reply");
  const rootRow = page.el("discord-log").children[1];
  assert.ok(rootRow.children.findIndex((child) => child.className === "thread-reply-row") > rootRow.children.findIndex((child) => child.className === "body"),
    "the thread reply-count decorator must sit underneath the root message");
  assert.equal(threadButton(page.el("discord-log").children[2]).textContent, "about 1 reply");
  // Drawn from All, which holds every row of Main: no read. `#220 view-switch-instant`.
  assert.deepStrictEqual(page.timelineCalls.slice(callsAtOpen).map(viewOf), [], "Main was read though All holds it");
  assert.equal(page.pageReads, readsAtOpen);
  const empty = newPage();
  empty.threadingSupported = true;
  await signIn(empty);
  await showDiscord(empty, [message({ content: "no threads yet" })]);
  assert.equal(empty.el("channel-view-tabs").hidden, true);
  // Always there, even with no threads yet: Main and All are still choices, and the thread list, which
  // says there are none yet (`#281 view-keys`).
  assert.deepStrictEqual(threadOptions(empty), [["main", "Main"], ["flat", "All"], ["threads", "Thread list"], ["transcripts", "Transcripts"]]);
});

test("the bar's thread picker opens a thread, All, and Main, and touching it reads the thread list once", async () => {
  const page = await threadPage();
  const picker = page.el("thread-select");
  const pick = async (value) => {
    picker.value = value;
    await picker.dispatch("change");
    await page.settle();
  };

  await pick("thread:spaces/A/threads/one & two");
  assert.deepStrictEqual(shownIds(page), ["201", "202"], "picking a thread did not open it");
  assert.equal(picker.value, "thread:spaces/A/threads/one & two");
  assert.equal(page.el("channel-navigation").hidden, false, "an open thread lost its heading");

  await pick("flat");
  assert.deepStrictEqual(shownIds(page), ["200", "201", "202", "203", "204"], "All did not show every message");
  assert.equal(picker.value, "flat");

  await pick("main");
  assert.deepStrictEqual(shownIds(page), ["200", "201", "203"], "Main did not come back");
  assert.equal(page.el("channel-navigation").hidden, true);

  // Touching the picker asks for the channel's thread list in the background, and only once a
  // minute: the view on screen does not change.
  const threadReads = () => page.timelineCalls.filter((call) => /view=threads/.test(call)).length;
  const before = threadReads();
  await picker.dispatch("pointerdown");
  await page.settle();
  assert.equal(threadReads(), before + 1, "touching the picker did not read the thread list");
  assert.deepStrictEqual(shownIds(page), ["200", "201", "203"], "the background read changed the view");
  await picker.dispatch("focus");
  await page.settle();
  assert.equal(threadReads(), before + 1, "a second touch read the thread list again at once");
  // The summaries' own names win once they are known.
  assert.ok(threadOptions(page).some(([, label]) => / · 1 · First discussion$/.test(label)),
    `the read thread list did not name the threads: ${JSON.stringify(threadOptions(page))}`);
});

test("a thread's summarised display name is what the picker calls it, when the server has one", async () => {
  const page = newPage();
  const data = threadData();
  page.threadingSupported = true;
  page.threads = data.threads.map((thread, i) => (i === 0 ? { ...thread, display_name: "deploy-rollback" } : thread));
  await signIn(page);
  await showDiscord(page, data.messages);
  await page.el("thread-select").dispatch("pointerdown");
  await page.settle();
  const labels = threadOptions(page).map(([, label]) => label);
  assert.ok(labels.some((label) => / · 1 · deploy-rollback · /.test(label)),
    `the display name did not win over the title and the prefix: ${JSON.stringify(labels)}`);
});

// --- `#375 read-aloud-latency`: one preparation at a time, and a tap takes its place ---------------

/** A channel of three threads' worth of rows in Read, with every preparation held until released. */
async function heldThreadPreparations() {
  const page = newPage();
  const data = threadData();
  data.messages.forEach((m) => { m.content = longMessage(m.id); });
  page.threadingSupported = true;
  page.threads = data.threads;
  const releases = [];
  page.prepareHold = () => new Promise((resolve) => { releases.push(resolve); });
  page.enableAbort();
  await signIn(page);
  await showDiscord(page, data.messages);
  await page.el("channel-view-flat").click();
  // Armed through the mode act, as `inReadingMode`: the button itself
  // now starts the first visible row at once (`#2003`), which is not
  // this helper's untapped-batch premise.
  page.pure("setReadingMode(true)");
  await page.settle();
  return { page, data, releases };
}

test("THE THREADS ON SCREEN ARE PREPARED A FEW AT A TIME, never one serial round-trip each", async () => {
  // `#2066 vibe-talk-page-freeze` (the #2059 note's S1), superseding #375's one-after-another:
  // that order was for a server whose every preparation fetched upstream in turn. Preparations
  // now mostly answer from the server's cache in milliseconds and the rest are bounded there,
  // so serial is a round-trip per thread on screen — bursts of about fifty in the owner's log.
  // A few at a time (PREPARE_GROUPS_AT_ONCE), started most-wanted first, each kept as it lands;
  // never the whole screen at once, which is the burst #375 measured at 46 to 53 s each.
  const { page, data, releases } = await heldThreadPreparations();
  assert.ok(page.prepareCalls.length >= 2, "the thread groups were asked for one after another");
  assert.ok(page.maxPreparesInFlight >= 2, "no two groups overlapped");
  assert.ok(page.maxPreparesInFlight <= 4, "more than the bound were in flight at once");
  // Answering those in flight asks for the rest: every group is asked for, none twice.
  for (const release of releases.splice(0)) release();
  await page.settle();
  for (const release of releases.splice(0)) release();
  await page.settle();
  assert.equal(page.prepareCalls.length, 3, "a thread group was never asked for, or was asked twice");
  assert.deepEqual(page.prepareCalls.map((call) => [call.thread_id || null, call.ids]).sort(), [
    [null, ["200"]], [data.threads[0].id, ["201", "202"]], [data.threads[1].id, ["203", "204"]],
  ].sort());
});

test("a tap that needs preparing CANCELS the batch in flight, reads at once, and the batch resumes", async () => {
  const { page, data, releases } = await heldThreadPreparations();
  // The batch's groups are in flight together now (`#2066`): asked together, before any lands.
  assert.ok(page.prepareCalls.length >= 2, "the batch was not in flight together");
  const batchSignal = page.prepareSignals[0];
  assert.ok(batchSignal, "the batch cannot be cancelled");
  // The tap's own preparation is answered at once; only the batch is held.
  page.prepareHold = (asked) => (asked.ids.includes("203") && asked.ids.length === 1
    ? null : new Promise((resolve) => { releases.push(resolve); }));
  const row = [...page.el("discord-log").children].find((li) => li.getAttribute("data-id") === "203");
  await row.dispatch("click", {});
  await page.settle();
  assert.equal(batchSignal.aborted, true, "the batch's request was left ahead of the tap's on the server");
  const tapCall = page.prepareCalls.find((call) => call.ids.length === 1 && call.ids[0] === "203");
  assert.ok(tapCall, `the tap did not prepare its own row: ${JSON.stringify(page.prepareCalls)}`);
  assert.equal(tapCall.thread_id, data.threads[1].id);
  assert.equal(page.players.length, 1, "the read waited for the batch");
  assert.match(page.players[0].url, /ticket-for-203\?selection=tap-/);
  // ...and the batch starts again behind the read, without the row the tap prepared.
  const after = page.prepareCalls.slice(page.prepareCalls.indexOf(tapCall) + 1);
  assert.ok(after.length >= 1, "the batch did not resume");
  assert.ok(after.every((call) => call.ids.length > 0 && !call.ids.includes("203")),
    `the resumed batch asked again for the row the tap prepared: ${JSON.stringify(after)}`);
  // The batch's bound plus the tap's own, at the transient worst (`#2066`).
  assert.ok(page.maxPreparesInFlight <= 5, "more than the bound and the tap's were in flight");
});

test("a batch cancelled while it was being answered keeps nothing it was answered with", async () => {
  // Changing the pace forgets every ticket; a batch already in flight at the old pace must not put
  // them back.
  const { page, releases } = await heldThreadPreparations();
  const first = page.prepareSignals[0];
  const atOldPace = page.prepareCalls.length;
  page.prepareHold = null;
  page.el("read-speed-box").value = "150";
  await page.el("read-speed-box").dispatch("change");
  await page.settle();
  assert.equal(first.aborted, true, "the batch at the old pace was left running");
  for (const release of releases.splice(0)) release();
  await page.settle();
  const speeds = page.prepareCalls.slice(atOldPace).map((call) => call.speed);
  assert.ok(speeds.length > 0 && speeds.every((speed) => speed === 1.5), `re-prepared at ${speeds}`);
});

test("a failed standalone send keeps its text in a retryable row and its composer usable", async () => {
  const page = newPage();
  await signIn(page);
  await showDiscord(page, []);
  page.replyResponse = errorResponse(502, "chat_error", "Google Chat returned HTTP 502");
  page.el("channel-compose-text").value = "do not lose this";
  await page.el("channel-send").click();
  assert.equal(page.el("channel-compose-text").value, "");
  assert.match(outgoingRows(page)[0].text(), /do not lose this/);
  assert.match(outgoingRows(page)[0].text(), /Discord didn't answer/);
  assert.equal(savedOutgoing(page)[0].remaining, "do not lose this");
  assert.ok(outgoingRetry(outgoingRows(page)[0]));
  assert.equal(page.el("channel-send").disabled, false);
  assert.equal(page.el("channel-compose-text").disabled, false);
});

test("an expired older-thread cursor starts a fresh snapshot and makes older paging usable again", async () => {
  const page = await mainOnlyThreadPage();
  let snapshots = 0;
  page.timeline = async (path) => {
    const before = new URL(path, "http://fixture.test").searchParams.get("before");
    if (before === "expired:cursor") {
      return json(400, { error: "refused", detail: "this timeline cursor has expired; refresh the channel" });
    }
    if (!before) snapshots += 1;
    return json(200, timelineAnswer({
      view: "thread", messages: before ? [page.messages[1]] : [page.messages[2]],
      thread: page.threads[0], has_threads: true, has_more: !before,
      next_before: before ? null : snapshots === 1 ? "expired:cursor" : "fresh:cursor",
    }));
  };
  await threadBadge(page.el("discord-log").children[1]).click();
  await page.el("load-older").click();
  assert.equal(snapshots, 2, "the expired snapshot was never replaced");
  assert.match(page.el("status").textContent, /snapshot expired.*Refreshed/);
  assert.equal(page.el("error").hidden, true);
  assert.equal(page.el("load-older").disabled, false);
  await page.el("load-older").click();
  assert.equal(new URL(page.timelineCalls.at(-1), "http://fixture.test").searchParams.get("before"), "fresh:cursor");
  assert.deepEqual(page.el("discord-log").children.map((row) => row.getAttribute("data-id")), ["201", "202"]);
  assert.equal(page.el("load-older").hidden, true);
});

test("background polling keeps walked thread history but an explicit refresh replaces its snapshot", async () => {
  const page = await threadPage();
  let snapshots = 0;
  page.timeline = async (path) => {
    const before = new URL(path, "http://fixture.test").searchParams.get("before");
    if (!before) snapshots += 1;
    return json(200, timelineAnswer({
      view: "thread", messages: [before ? page.messages[1] : page.messages[2]],
      thread: page.threads[0], has_threads: true, has_more: true,
      next_before: before ? "walked:cursor" : `fresh:${snapshots}`,
    }));
  };
  await threadBadge(page.el("discord-log").children[1]).click();
  await page.el("load-older").click();
  assert.equal(page.el("discord-log").children.length, 2);
  page.expireTimers(DISCORD_POLL_MS);
  await page.settle();
  assert.equal(page.el("discord-log").children.length, 2, "polling threw away the walked history");
  page.el("scroll-area").scrollTop = 0;
  await pullDown(page, PULL_ARM_PX);
  assert.equal(page.el("discord-log").children.length, 1, "explicit refresh retained the old snapshot");
  const fresh = `fresh:${snapshots}`;
  await page.el("load-older").click();
  assert.equal(new URL(page.timelineCalls.at(-1), "http://fixture.test").searchParams.get("before"), fresh);
});

test("a failed fetch from a context already left cannot raise an error over the new view", async () => {
  const page = await threadPage();
  const standard = page.timeline;
  let finish;
  page.timeline = (path) => path.includes("view=threads")
    ? new Promise((resolve) => { finish = resolve; }) : standard(path);
  const pending = page.el("channel-view-threads").click();
  await page.settle();
  await page.el("channel-view-flat").click();
  finish(json(502, { error: "chat_error", detail: "the abandoned request failed" }));
  await pending;
  assert.equal(page.el("channel-view-flat").getAttribute("aria-pressed"), "true");
  assert.equal(page.el("discord-log").children.length, 5);
  assert.equal(page.el("error").hidden, true);
});

test("Send shows a local message and clears the composer before the network answers", async () => {
  const page = newPage();
  await signIn(page);
  await showDiscord(page, []);
  assertMarkupContains("pane-discord", "outgoing-log");
  assert.ok(markupPlace("outgoing-log").at > markupPlace("discord-log").at);
  assert.ok(markupPlace("outgoing-log").at < markupPlace("channel-composer").at);
  const finish = delayedReply(page);
  await page.el("channel-compose-text").setValue("the first message");
  const submitted = page.el("channel-send").click();
  // No yielding or network completion: this is the responsiveness the user actually experiences.
  assert.equal(page.el("channel-compose-text").value, "");
  assert.equal(outgoingRows(page).length, 1);
  assert.match(outgoingRows(page)[0].text(), /the first message/);
  assert.equal(outgoingRows(page)[0].getAttribute("data-send-state"), "sending");
  assert.ok(outgoingSpinner(outgoingRows(page)[0]), "an in-flight message has no progress indicator");
  assert.equal(page.el("channel-send").disabled, false);
  assert.equal(page.el("channel-compose-text").disabled, false);
  await page.el("channel-compose-text").setValue("a newer draft");
  finish(json(200, { posted: message({ id: "9101", content: "the first message" }) }));
  await submitted;
  await page.settle();
  assert.equal(page.el("channel-compose-text").value, "a newer draft",
    "the first response erased text typed while it was on the network");
  assert.equal(outgoingRows(page).length, 0, "the confirmed message still has a second local bubble");
  assert.equal(shownIds(page).filter((id) => id === "9101").length, 1);
});

test("Send on an explicit reply closes its editor immediately and never clears a later reply draft", async () => {
  const page = newPage();
  await signIn(page);
  const messages = [message({ id: "9110", content: "question" })];
  await openReplyOn(page, messages);
  const finish = delayedReply(page);
  await page.el("reply-text").setValue("my answer");
  const submitted = page.el("reply-send").click();
  assert.equal(page.screen(), "main", "reply stayed open waiting for the provider");
  assert.equal(page.el("reply-text").value, "");
  assert.match(outgoingRows(page)[0].text(), /my answer/);
  assert.equal(savedOutgoing(page)[0].replyTo, "9110");
  await openReplyOn(page, messages);
  await page.el("reply-text").setValue("another thought on the same question");
  finish(json(200, { posted: message({ id: "9111", content: "my answer", reply_to: "9110" }) }));
  await submitted;
  await page.settle();
  assert.ok(replyInStream(page), "a completed earlier send closed the newer editor");
  assert.equal(page.el("reply-text").value, "another thought on the same question");
  assert.equal(JSON.parse(page.storage.get("vibe-talk.voice.drafts"))["9110"],
    "another thought on the same question");
});

test("a rejected send stops spinning, keeps its text, and allows an explicit retry", async () => {
  const page = newPage();
  await signIn(page);
  await showDiscord(page, []);
  page.replyResponse = errorResponse(403, "refused", "You cannot post to this channel.");
  await page.el("channel-compose-text").setValue("retained after refusal");
  await page.el("channel-send").click();
  await page.settle();
  const failed = outgoingRows(page)[0];
  assert.equal(failed.getAttribute("data-send-state"), "failed");
  assert.equal(outgoingSpinner(failed), undefined);
  assert.match(failed.text(), /You cannot post to this channel/);
  assert.equal(savedOutgoing(page)[0].remaining, "retained after refusal");
  assert.equal(page.el("channel-compose-text").value, "");
  assert.ok(outgoingRetry(failed));
  page.replyResponse = async () => json(200, {
    posted: message({ id: "9121", content: "retained after refusal" }),
  });
  await outgoingRetry(failed).click();
  await page.settle();
  assert.deepEqual(page.repliesPosted.map((call) => sentWithoutKey(call.body)), [
    { text: "retained after refusal" }, { text: "retained after refusal" },
  ]);
  assert.equal(outgoingRows(page).length, 0);
});

test("transport failure says delivery is unconfirmed and never automatically retries", async () => {
  const page = newPage();
  await signIn(page);
  await showDiscord(page, []);
  page.replyResponse = async () => { throw new TypeError("Failed to fetch"); };
  await page.el("channel-compose-text").setValue("possibly received upstream");
  await page.el("channel-send").click();
  await page.settle();
  const pending = outgoingRows(page)[0];
  assert.equal(pending.getAttribute("data-send-state"), "unconfirmed");
  assert.equal(outgoingSpinner(pending), undefined);
  assert.match(pending.text(), /May have posted\. Check the thread, then Retry or Dismiss\./);
  assert.match(pending.text(), /possibly received upstream/);
  assert.ok(outgoingRetry(pending));
  await reReadChannel(page);
  await page.settle();
  assert.equal(page.repliesPosted.length, 1, "a poll retried an ambiguous delivery");
  assert.equal(outgoingRows(page).length, 1, "a poll lost the only local record of the send");
});

test("partial delivery with zero confirmed parts still requires a deliberate retry", async () => {
  const page = newPage();
  await signIn(page);
  await showDiscord(page, []);
  page.replyResponse = async () => json(207, {
    error: "partially_posted", posted: 0, unsent: "maybe already posted",
    detail: "Google Chat returned HTTP 502",
  });
  await page.el("channel-compose-text").setValue("maybe already posted");
  await page.el("channel-send").click();
  await page.settle();
  assert.equal(outgoingRows(page)[0].getAttribute("data-send-state"), "unconfirmed");
  assert.match(outgoingRows(page)[0].text(), /check.*history|history.*check/i);
  assert.equal(savedOutgoing(page)[0].remaining, "maybe already posted");
  assert.equal(page.repliesPosted.length, 1);
});

test("a pending send survives channel refresh, navigation and reload without replay", async () => {
  const page = newPage();
  const other = { id: "2220000000000000002", label: "other", writable: true };
  page.channels.push(other);
  await signIn(page);
  await showDiscord(page, []);
  const finish = delayedReply(page);
  await page.el("channel-compose-text").setValue("still waiting for confirmation");
  const submitted = page.el("channel-send").click();
  await page.settle();
  const localId = outgoingRows(page)[0].getAttribute("data-outgoing-id");
  await reReadChannel(page);
  assert.equal(outgoingRows(page)[0].getAttribute("data-outgoing-id"), localId);
  page.el("discord-channel").value = other.id;
  await page.el("discord-channel").dispatch("change");
  assert.equal(outgoingRows(page).length, 0, "channel A's local message leaked into channel B");
  page.el("discord-channel").value = CHANNEL.id;
  await page.el("discord-channel").dispatch("change");
  assert.equal(outgoingRows(page)[0].getAttribute("data-outgoing-id"), localId);
  // A reload loses the browser's knowledge of the in-flight request. It must not pretend it
  // knows whether the provider accepted it, and must not create a second POST on its own.
  const again = reloadWith(new Map(page.storage), [], (p) => p.channels.push(other));
  await signIn(again);
  await reopenedChannel(again);
  assert.equal(again.repliesPosted.length, 0);
  assert.equal(outgoingRows(again)[0].getAttribute("data-outgoing-id"), localId);
  assert.equal(outgoingRows(again)[0].getAttribute("data-send-state"), "unconfirmed");
  assert.match(outgoingRows(again)[0].text(), /still waiting for confirmation/);
  finish(json(200, { posted: message({ id: "9141", content: "still waiting for confirmation" }) }));
  await submitted;
});

test("retry retains its original channel, thread and reply target after navigation and reload", async () => {
  // From Main, picked over the default All (`#189 restore-ui-state`): All would show the thread's
  // unsent reply after leaving the thread, and Main is the view that must not.
  const page = await threadPage("main");
  await threadBadge(page.el("discord-log").children[1]).click();
  await replyButton(page.el("discord-log").children[1]).click();
  page.replyResponse = errorResponse(403, "refused", "permission changed");
  await page.el("reply-text").setValue("answer only inside this thread");
  await page.el("reply-send").click();
  await page.settle();
  const original = page.repliesPosted[0];
  await page.el("thread-back").click();
  assert.equal(outgoingRows(page).length, 0);
  const again = reloadWith(new Map(page.storage), page.messages, (p) => {
    p.threadingSupported = true;
    p.threads = page.threads;
  });
  await signIn(again);
  await reopenedChannel(again);
  await threadBadge(again.el("discord-log").children[1]).click();
  await outgoingRetry(outgoingRows(again)[0]).click();
  await again.settle();
  assert.equal(again.repliesPosted[0].path, original.path);
  assert.deepEqual(sentWithoutKey(again.repliesPosted[0].body), {
    text: "answer only inside this thread", thread_id: page.threads[0].id, reply_to: "202",
  });
});

// --- messages read automatically -----------------------------------------------------------------
//
// `#196 auto-read-noise`. The server judges every message it serves against the owner's noise rules
// and says so on the message as `noise: true`. Everything below drives the real page against that
// flag. The fixture deliberately sets the flag rather than matching text, because the page must not
// match text either: one predicate, and it is the server's.

/** The owner's evidence in miniature: a question, the agent's placeholder, and the answer. */
const placeholderChannel = () => [
  message({ id: "9400000000000000001", author: "alice", author_is_bot: false, content: "Is the nightly build green?" }),
  message({ id: "9400000000000000002", content: "_Working…_", noise: true }),
  message({ id: "9400000000000000003", content: "Yes. It went green after the fixture was renewed." }),
];

const notNoiseButton = (li) => li.descendants().find((node) => node.className === "not-noise-button");

test("A PLACEHOLDER THE SERVER READS AUTOMATICALLY IS DIMMED, NOT HIDDEN, AND NOT UNREAD", async () => {
  const page = newPage();
  await signIn(page);
  const rows = await showDiscord(page, placeholderChannel());
  assert.deepStrictEqual(
    shownIds(page),
    ["9400000000000000001", "9400000000000000002", "9400000000000000003"],
    "the channel view hid a placeholder; hiding is Hide read's job, and a hidden row cannot be rescued"
  );
  assert.deepStrictEqual(
    [...rows].map((li) => li.getAttribute("data-noise")),
    ["false", "true", "false"],
    "the row state disagrees with the server's verdict"
  );
  // Quiet, by the stylesheet's own rule for exactly this attribute: dimmed and drained of colour.
  const quiet = cssBlock('#discord-log li.discord-message[data-noise="true"]');
  assert.match(quiet, /opacity:\s*0?\.\d+/, "a noise row is drawn at full strength");
  assert.match(quiet, /grayscale\(1\)/, "a noise row keeps its colour, so it reads as unread");
  // ...and it is not ALSO drawn as something the reader declared, which it is not.
  assert.equal(rows[1].getAttribute("data-archived"), "false");
  // The page decided nothing from the text: a message that merely LOOKS like the placeholder but
  // that the server did not flag is an ordinary row.
  const lookalike = newPage();
  await signIn(lookalike);
  const [plain] = await showDiscord(lookalike, [message({ id: "9400000000000000009", content: "_Working…_" })]);
  assert.equal(plain.getAttribute("data-noise"), "false", "the page matched text on its own");
});

test("a threaded channel hides placeholders under Hide read and dims them otherwise", async () => {
  const page = newPage();
  page.threadingSupported = true;
  await signIn(page);
  await showDiscord(page, placeholderChannel());
  assert.equal(shownIds(page).length, 3, "the threaded channel view dropped a placeholder");
  assert.equal(page.el("discord-log").children[1].getAttribute("data-noise"), "true");
  await chooseReadMode(page, "Fold read");
  assert.equal(shownIds(page).length, 3, "Fold read took a placeholder out of a threaded channel");
  assert.equal(page.el("discord-log").children[1].getAttribute("data-noise"), "true",
    "Fold read did not dim the placeholder");
  await page.el("todo-filter").click();
  await page.settle();
  assert.equal(shownIds(page).length, 3, "turning Fold read off changed the placeholders shown");
});

test("a placeholder arriving during a call is shown but never relayed to the agent", async () => {
  // The relay is "read new" during a call. Announcing "a new message: Working…" while the owner
  // drives is the noise he asked to be rid of.
  const page = newPage();
  await startTalking(page);
  page.messages = [];
  await cycleView(page);
  await page.settle();
  const stream = page.stream();
  await setReadNew(page, "full");
  await deliver(page, stream, sseMessage(message({ id: "9400000000000000010", content: "_Working…_", noise: true })));
  await speakRelay(page);
  assert.deepStrictEqual(relayed(page), [], "a placeholder was read into the call");
  assert.equal(
    shownIds(page).filter((id) => id === "9400000000000000010").length,
    1,
    "the placeholder belongs in the channel view; it is the RELAY that is suppressed"
  );
  // The control: the answer that follows IS relayed.
  await deliver(page, stream, sseMessage(message({ id: "9400000000000000011", content: "The deploy finished cleanly." })));
  await speakRelay(page);
  const sent = relayed(page);
  assert.equal(sent.length, 1, "the real message after the placeholder was not relayed");
  assert.match(sent[0].text, /deploy finished cleanly/);
  assert.doesNotMatch(sent[0].text, /Working/, "the placeholder rode along with the real message");
});

test("read-aloud does not prepare a placeholder, and a tap on one still reads it", async () => {
  const page = newPage();
  await signIn(page);
  const rows = await inReadingMode(page, placeholderChannel());
  const prepared = page.prepareCalls.flatMap((call) => call.ids || []);
  assert.ok(prepared.includes("9400000000000000003"), "read-aloud prepared nothing at all");
  assert.ok(
    !prepared.includes("9400000000000000002"),
    "read-aloud spent a preparation on a placeholder nobody is going to ask to hear"
  );
  // An explicit tap is an explicit request: skipping it would be a control that does nothing. The
  // tap prepares that one row itself and reads it. `#191 read-aloud-first-lag`.
  const preparedBefore = page.prepareCalls.length;
  await rows[1].dispatch("click", {});
  await page.settle();
  assert.deepStrictEqual(
    page.prepareCalls[preparedBefore] && page.prepareCalls[preparedBefore].ids,
    ["9400000000000000002"],
    "the tap did not prepare the placeholder it asked for"
  );
  assert.match(
    (page.players[0] || {}).url || "",
    /^\/api\/v1\/speech\/ticket-for-9400000000000000002\?selection=/,
    "a tapped placeholder was not read"
  );
});

test("a placeholder and the answer seconds after it stay two rows", async () => {
  // Combined, the row would be neither read nor quiet, and "Working…" would head the real answer.
  const page = newPage();
  await signIn(page);
  const at = Date.parse("2026-10-04T10:00:00.000Z");
  const rows = await showDiscord(page, [
    message({ id: "9400000000000000020", content: "_Working…_", noise: true, timestamp: new Date(at).toISOString() }),
    message({ id: "9400000000000000021", content: "Done: the cache key now includes the region.", timestamp: new Date(at + 2000).toISOString() }),
  ]);
  assert.equal(rows.length, 2, "a placeholder was combined into the answer that followed it");
  assert.equal(rows[0].getAttribute("data-noise"), "true");
  assert.equal(rows[1].getAttribute("data-noise"), "false");
});

test("`#3401 bridge-warnings-auto-read`: a bridge warning stays in the thread, folds with the read messages, and autoplay skips it both ways", async () => {
  // The server judges the shape and the author (`noise.rs`, where the lookalikes are tested);
  // the page only spends the flag. What this walk proves is where it spends it, because the
  // owner's ask named the surfaces: visible, folded, and never read aloud by a sweep.
  const warning = "[agentctl chat bridge] WARNING: _1 of your messages to coord5 has not reached " +
    "it, the oldest sent 5 min ago (20:40 ET, \"message a\"). Why: request remains pending. " +
    "This notice is updated in place in 5 min unless they are delivered; `agentctl chat alarm ack` " +
    "silences it until the held messages or the reason change._";
  const real = "[coordinator] [agentctl chat bridge] WARNING: missed when printed, posted from " +
    "the transcript 3 min later\nthe gate is green";
  const ids = [1, 2, 3, 4, 5].map((n) => `940000000000000010${n}`);
  const channel = () => [
    message({ id: ids[0], content: "the first real message", timestamp: "2026-08-19T05:30:00.000Z" }),
    message({ id: ids[1], content: "a message already dealt with", timestamp: "2026-08-19T05:31:00.000Z" }),
    message({ id: ids[2], content: warning, noise: true, timestamp: "2026-08-19T05:32:00.000Z" }),
    message({ id: ids[3], content: real, timestamp: "2026-08-19T05:33:00.000Z" }),
    message({ id: ids[4], content: "the last real message", timestamp: "2026-08-19T05:34:00.000Z" }),
  ];

  // Fold read: the warning is drawn first, dimmed and rescuable, and it takes its own row
  // rather than heading the real reply under it. With the message above it Done, the two are
  // one read run, while the reply under a warning line stays out of any run.
  const page = newPage(new Map([["vibe-talk.voice.mark-read-fold-guard", "0"]]));
  await signIn(page);
  await showDiscord(page, channel());
  assert.ok(shownIds(page).includes(ids[2]), "the warning was taken out of the thread");
  assert.equal(rowWithId(page, ids[2]).getAttribute("data-noise"), "true");
  assert.equal(notNoiseButton(rowWithId(page, ids[2])).hidden, false, "a warning offers no rescue");
  assert.equal(rowWithId(page, ids[3]).getAttribute("data-noise"), "false",
    "the page hid a real reply because its words look like a warning");
  await doneButton(rowWithId(page, ids[1])).click();
  await page.settle();
  await chooseReadMode(page, "Fold read");
  assert.ok(rowWithId(page, ids[2]).hasAttribute("data-read-run"),
    "Fold read did not fold the warning in with the read message above it");
  assert.equal(rowWithId(page, ids[3]).hasAttribute("data-read-run"), false,
    "Fold read folded the real reply under a warning line");

  // Autoplay, both ways, with the warning the only thing between real messages. The reply
  // under a warning line is read in each direction, so the sweep isn't skipping on words.
  const sweep = async (mode, start, ends) => {
    const swept = newPage(new Map([["vibe-talk.voice.autoplay", mode]]));
    await signIn(swept);
    const rows = await inReadingMode(swept, channel().filter((m) => m.id !== ids[1]));
    await rows[start].dispatch("click", {});
    await swept.settle();
    for (let at = 0; at < ends; at += 1) {
      await swept.players.at(-1).end();
      await swept.settle();
    }
    return readAloudMessages(swept);
  };
  assert.deepEqual(await sweep("1", 0, 2), [ids[0], ids[3], ids[4]],
    "the forward sweep read the warning, or skipped a real message round it");
  assert.deepEqual(await sweep("reverse", 3, 2), [ids[4], ids[3], ids[0]],
    "the reverse sweep read the warning, or skipped a real message round it");
});

test("NOT NOISE RESCUES ONE MESSAGE: THE SERVER IS TOLD, AND THE ROW IS ORDINARY AT ONCE", async () => {
  const page = newPage();
  await signIn(page);
  const rows = await showDiscord(page, placeholderChannel());
  assert.equal(notNoiseButton(rows[0]).hidden, true, "Not noise is offered on an ordinary row");
  assert.equal(notNoiseButton(rows[1]).hidden, false, "a noise row offers no way to rescue it");

  await notNoiseButton(rows[1]).click();
  await page.settle();
  assert.deepStrictEqual(
    page.notNoiseCalls,
    [{ messages: ["9400000000000000002"] }],
    "the rescue named the wrong message, or was not sent"
  );
  const rescued = page.el("discord-log").children[1];
  assert.equal(rescued.getAttribute("data-noise"), "false", "the rescued row is still drawn as noise");
  assert.equal(notNoiseButton(rescued).hidden, true, "Not noise is still offered on a rescued row");
  assert.match(page.el("status").textContent, /no longer read automatically/);
  // ...and the next read agrees, because the server recorded it rather than this page remembering.
  await reReadChannel(page);
  assert.equal(page.el("discord-log").children[1].getAttribute("data-noise"), "false");
  // With Hide read on it is now something to deal with.
  await chooseReadMode(page, "Fold read");
  assert.ok(shownIds(page).includes("9400000000000000002"), "the rescued message is still hidden");
});

test("SETTINGS LISTS THE SERVER'S RULES, QUOTES HOW THEY MATCH, AND COUNTS WHAT THEY CATCH", async () => {
  const page = newPage();
  await signIn(page);
  await showDiscord(page, [...placeholderChannel(), message({ id: "9400000000000000030", content: "Thinking…" })]);
  await page.el("open-settings").click();
  await page.settle();
  assert.equal(page.el("noise-editor").hidden, false, "the editor is hidden from a server that sends the rules");
  assert.equal(page.el("noise-matching").textContent, NOISE_MATCHING, "the server's sentence was not quoted");
  const ruleTexts = () =>
    page.el("noise-rule-list").children.map((li) =>
      li.descendants().find((node) => node.className === "noise-rule-text").textContent
    );
  assert.deepStrictEqual(ruleTexts(), ["Working…"]);
  assert.equal(page.el("noise-count").textContent, "Matches 1 of the 4 loaded messages.");

  // ADD: the whole list goes to the server, the editor redraws from its answer, and the channel is
  // re-read so the count is the server's verdict under the new list, not a guess made here.
  page.judgeNoise = (m, rules) => rules.some((rule) => String(m.content).includes(rule.replace(/^_|_$/g, "")));
  const readsBefore = page.pageReads;
  page.el("noise-rule-new").value = "  Thinking…  ";
  await page.el("add-noise-rule").click();
  await page.settle();
  assert.deepStrictEqual(page.noiseRuleCalls.at(-1), { rules: ["Working…", "  Thinking…  ".trim()] });
  assert.deepStrictEqual(ruleTexts(), ["Working…", "Thinking…"]);
  assert.equal(page.el("noise-rule-new").value, "", "the field still holds what was added");
  assert.ok(page.pageReads > readsBefore, "the channel was not re-read under the new rules");
  assert.equal(page.el("noise-count").textContent, "Matches 2 of the 4 loaded messages.");
  assert.match(page.el("noise-state").textContent, /Added/);

  // REMOVE: the list without that rule.
  const removeFirst = page.el("noise-rule-list").children[0].descendants()
    .find((node) => String(node.className).includes("noise-rule-remove"));
  await removeFirst.click();
  await page.settle();
  assert.deepStrictEqual(page.noiseRuleCalls.at(-1), { rules: ["Thinking…"] });
  assert.deepStrictEqual(ruleTexts(), ["Thinking…"]);
  assert.equal(page.el("noise-count").textContent, "Matches 1 of the 4 loaded messages.");

  // A blank add sends nothing and says why.
  const calls = page.noiseRuleCalls.length;
  page.el("noise-rule-new").value = "   ";
  await page.el("add-noise-rule").click();
  await page.settle();
  assert.equal(page.noiseRuleCalls.length, calls, "a blank rule reached the server");
  assert.match(page.el("noise-state").textContent, /Type the message/);
});

test("a refused save leaves the list as the server holds it and says why", async () => {
  const page = newPage();
  page.noiseStatus = 503;
  await signIn(page);
  await page.el("open-settings").click();
  page.el("noise-rule-new").value = "Thinking…";
  await page.el("add-noise-rule").click();
  await page.settle();
  assert.equal(page.el("error").hidden, false, "a refused save said nothing");
  assert.match(page.el("error").textContent, /storage_not_configured/);
  assert.equal(page.el("noise-rule-list").children.length, 1, "the editor showed a rule the server did not keep");
});

test("an older server's missing rules hide the editor rather than show an empty list", async () => {
  const page = newPage();
  page.noiseRules = undefined;
  await signIn(page);
  await page.el("open-settings").click();
  assert.equal(page.el("noise-editor").hidden, true, "an editor for a list the server never sent");
  assert.match(page.el("noise-state").textContent, /does not say/);
});

test("the Mark-read automatically group explains itself in Help, where its ? leads", () => {
  // `#347 settings-prose`: "Mark-read automatically", the owner's name for "Read automatically".
  const group = settingsGroup("Mark-read automatically");
  assert.match(group, /data-help="auto-read"/, "the group offers no way to reach the detail");
  const help = helpEntry("auto-read");
  assert.match(help, /whole text/, "Help does not say a rule must match the whole message");
  assert.match(help, /<code>\*<\/code>/, "Help does not say how a prefix rule is written");
  assert.match(help, /Not noise/, "Help does not say how to rescue a message a rule caught");
  // `#3401 bridge-warnings-auto-read`: Help says the bridge's warnings count as read, and what
  // keeps a real reply under a warning line unread.
  assert.match(help, /chat bridge's own warnings/, "Help does not mention the bridge's warnings");
  assert.match(help, /under a warning line/, "Help does not say a real reply under a warning stays unread");
  assert.match(help, /voice\s+agent\s+cannot\s+change/, "Help does not say who may change the rules");
});

// --- `#847 read-aloud-table-rows`: a table read a row at a time, its cells lit in step -----------------

const TABLE_HTML = "<table>\n<thead>\n<tr>\n<th>Lane</th>\n<th>Status</th>\n<th>Owner</th>\n</tr>\n</thead>\n" +
  "<tbody>\n<tr>\n<td>one</td>\n<td>open</td>\n<td>alice</td>\n</tr>\n<tr>\n<td>two</td>\n<td></td>\n<td>bob</td>\n</tr>\n" +
  "</tbody>\n</table>\n";

test("`#847 read-aloud-table-rows`: a table is read a row at a time, its cells lit left to right in step with the voice, none skipped and never ahead", async () => {
  // The owner: "after reading the upper left cell, it jumped down to the cell directly below it ... skipped ...
  // highlights proceeded faster than they should. I expected it to read a row at a time from left to right".
  const page = newPage();
  page.enableStreamedAudio();
  page.enableAbort();
  const highlights = page.enableHighlights();
  // What the server says of each row: "Lane: one. Status: open. Owner: alice." and "Lane: two. Owner: bob."
  const row = (at, chars) => ({ kind: "table", spoken: true, chars, element: 0, piece: at, pieces: 2 });
  page.speechBlocks[BLOCKED_ID] = [row(0, 38), row(1, 21)];
  await signIn(page);
  const rows = await inReadingMode(page, [message({ id: BLOCKED_ID,
    content: "| Lane | Status | Owner |\n|---|---|---|\n| one | open | alice |\n| two |  | bob |",
    content_html: TABLE_HTML })]);
  await rows[0].dispatch("click", {});
  await page.settle();
  assert.equal(page.el("read-steer-count").text(), "1 of 2", "the table is not read a row at a time");
  assert.equal(blockOf(page.audioStreams[0].url), "0");
  // A third of a second has arrived: however far the clock runs on, the light waits on the voice.
  const first = page.audioStreams[0];
  first.controller.bytes(joined(wavHeader(1000, 1), pcm(...new Array(300).fill(0x2000))));
  await page.settle();
  const started = page.audio.sources.at(-1).startedAt;
  page.audio.currentTime = started + 2.5;
  page.expireTimers(150);
  await page.settle();
  assert.equal(litSentence(highlights), "one", "the light ran ahead of the audio");
  // All of the row arrives, 2.6 s, with no stall before it (the clock back where the audio is): the light
  // walks its cells left to right, each in turn, none skipped.
  page.audio.currentTime = started + 0.2;
  first.controller.bytes(pcm(...new Array(2300).fill(0x2000)));
  first.controller.drop();
  await page.settle();
  const walked = [];
  for (let at = 0.05; at < 2.6; at += 0.1) {
    page.audio.currentTime = started + at;
    page.expireTimers(150);
    await page.settle();
    const lit = litSentence(highlights);
    if (lit !== walked.at(-1)) walked.push(lit);
  }
  assert.deepStrictEqual(walked, ["one", "open", "alice"], "the row's cells were not lit in turn, left to right");
  // The next row: its own cells, an empty one passed over as the voice passes over it.
  await page.el("read-next").click();
  await page.settle();
  assert.equal(page.el("read-steer-count").text(), "2 of 2");
  const second = page.audioStreams.at(-1);
  second.controller.bytes(joined(wavHeader(1000, 1), pcm(...new Array(1500).fill(0x2000))));
  second.controller.drop();
  await page.settle();
  const next = page.audio.sources.at(-1).startedAt;
  const again = [];
  for (let at = 0.05; at < 1.5; at += 0.1) {
    page.audio.currentTime = next + at;
    page.expireTimers(150);
    await page.settle();
    const lit = litSentence(highlights);
    if (lit !== again.at(-1)) again.push(lit);
  }
  assert.deepStrictEqual(again, ["two", "bob"], "the second row's cells were not lit in turn");
});

test("`#847 read-aloud-table-rows`: a table whose drawn rows are not as many as the pieces read still reads, lighting nothing inside it", async () => {
  const page = newPage();
  page.enableStreamedAudio();
  page.enableAbort();
  const highlights = page.enableHighlights();
  // The server reads three rows; the page drew two.
  const row = (at) => ({ kind: "table", spoken: true, chars: 20, element: 0, piece: at, pieces: 3 });
  page.speechBlocks[BLOCKED_ID] = [row(0), row(1), row(2)];
  await signIn(page);
  // Cells that end sentences: the table's own sentences run across every row, and must not be lit either.
  const rows = await inReadingMode(page, [message({ id: BLOCKED_ID,
    content: "| Lane | Status |\n|---|---|\n| one | Done. Shipped. |\n| two | Open. Waiting. |",
    content_html: "<table>\n<thead>\n<tr>\n<th>Lane</th>\n<th>Status</th>\n</tr>\n</thead>\n<tbody>\n" +
      "<tr>\n<td>one</td>\n<td>Done. Shipped.</td>\n</tr>\n<tr>\n<td>two</td>\n<td>Open. Waiting.</td>\n</tr>\n</tbody>\n</table>\n" })]);
  await rows[0].dispatch("click", {});
  await page.settle();
  assert.equal(page.el("read-steer-count").text(), "1 of 3", "the read did not go on in the server's pieces");
  const stream = page.audioStreams[0];
  stream.controller.bytes(joined(wavHeader(1000, 1), pcm(...new Array(1500).fill(0x2000))));
  stream.controller.drop();
  await page.settle();
  page.audio.currentTime = page.audio.sources.at(-1).startedAt + 0.7;
  page.expireTimers(150);
  await page.settle();
  assert.equal(litSentence(highlights), "", "something inside a table whose rows do not match was lit as if it were the row");
  await page.el("read-next").click();
  await page.settle();
  assert.equal(page.el("read-steer-count").text(), "2 of 3");
});

test("`#3509 elevenlabs-marker-drift`: a table row's cells take the audio cursor too, colons and all", async () => {
  // The #847 walk above feeds one continuous stretch, so it only ever
  // proved the share. Here the voice pauses where a voice does: 300 ms
  // between cells, a comma-length pause inside the second cell, and the
  // "Owner:" colon's own pause inside the third — measured real speech
  // puts those last two at the same length as the first. Shares alone
  // put the boundaries at 1.11 and 2.56 s of 4.0 s; the voice put them
  // at 1.4 and 2.9, and the cells have to light on the voice.
  const page = newPage();
  page.enableStreamedAudio();
  page.enableAbort();
  const highlights = page.enableHighlights();
  const row = (at, chars) => ({ kind: "table", spoken: true, chars, element: 0, piece: at, pieces: 2 });
  page.speechBlocks[BLOCKED_ID] = [row(0, 38), row(1, 21)];
  await signIn(page);
  const rows = await inReadingMode(page, [message({ id: BLOCKED_ID,
    content: "| Lane | Status | Owner |\n|---|---|---|\n| one | open | alice |\n| two |  | bob |",
    content_html: TABLE_HTML })]);
  await rows[0].dispatch("click", {});
  await page.settle();
  const quiet = (ms) => new Array(ms).fill(0);
  const loud = (ms) => new Array(ms).fill(0x2000);
  const first = page.audioStreams[0];
  first.controller.bytes(joined(wavHeader(1000, 1),
    pcm(...loud(1100), ...quiet(300), ...loud(400), ...quiet(200), ...loud(600),
      ...quiet(300), ...loud(400), ...quiet(250), ...loud(450))));
  await page.settle();
  first.controller.drop();
  await page.settle();
  const started = [...page.audio.sources]
    .filter((s) => s.buffer.getChannelData(0).some((x) => x !== 0)).at(-1).startedAt;
  const at = async (said) => {
    page.audio.currentTime = started + said;
    page.expireTimers(150);
    await page.settle();
    return litSentence(highlights);
  };
  assert.equal(await at(1.2), "one", "the share lit the second cell during the first cell's pause");
  assert.equal(await at(1.5), "open");
  assert.equal(await at(2.7), "open", "a colon or comma pause stole the third cell");
  assert.equal(await at(3.0), "alice");
  assert.equal(await at(3.9), "alice");
});

// --- `#1039 documents-read-parity`: the read-aloud owner reads a document ----------------------------
//
// Stage 2's entry point is exported and called by nothing on the page yet, so these drive it
// directly through the page's owner, as the documents view will. A document read must behave like
// a message read in every way but three: it asks after no channel or row, it archives nothing, and
// it never goes on to anything.

const DOC_BLOCKS = [
  "Opening block of the document says hello.",
  "Middle block first sentence stands here. Middle block second sentence follows it closely. " +
    "Middle block third sentence keeps the same thought going for a while longer still. " +
    "Middle block fourth sentence ends the thought at last.",
  "Closing block of the document says goodbye.",
];
const DOC_KINDS = [{ kind: "paragraph", spoken: true }, { kind: "paragraph", spoken: true },
  { kind: "paragraph", spoken: true }];

/** Ask the page's owner to read `doc`, as the documents view will; the promise it answers. */
function readDocumentNow(page, doc, from = null) {
  return page.pure(`readAloudOwner().readDocument(${JSON.stringify(doc)}, ${JSON.stringify(from)})`);
}
const playingId = (page) => page.pure("readAloudOwner().nowPlaying ? readAloudOwner().nowPlaying.id : null");
const playingKind = (page) => page.pure("readAloudOwner().nowPlaying ? readAloudOwner().nowPlaying.kind : null");
const ownerReadState = (page) => page.pure("readAloudOwner().readState");
const ownerPending = (page) => page.pure("readAloudOwner().pendingRead");
/** Every speech-prepare request the page made, as it went out. */
const prepareRequests = (page) => page.requests.filter((one) => /\/speech\/prepare$/.test(one));

/** Say every queued device utterance to its end, newest last, and let the page settle. */
async function sayAllUtterances(page) {
  for (let at = 0; at < page.deviceSpeech.utterances.length; at += 1) {
    page.deviceSpeech.utterances[at].end();
  }
  await page.settle();
}

test("`#1039 documents-read-parity`: a document by the device voice speaks at once, a block at a time, with no speech HTTP at all", async () => {
  const page = devicePage();
  await signIn(page);
  await showDiscord(page, [message({ content: "a message that is never read" })]);
  const asking = readDocumentNow(page, { key: "notes", title: "Notes", texts: DOC_BLOCKS });
  assert.equal(page.deviceSpeech.utterances.length, 1, "the first utterance waited past the call");
  await asking;
  assert.equal(playingId(page), "doc:notes");
  assert.equal(playingKind(page), "document");
  assert.deepEqual(page.prepareCalls, [], "a device document read prepared channel speech");
  assert.deepEqual(prepareRequests(page), [], "a device document read made a prepare request");
  assert.deepEqual(page.speakCalls, [], "a device document read fetched speech");
  assert.equal(page.players.length, 0, "a device document read built an audio player");
  assert.equal(page.el("read-steer-count").text(), "1 of 3");
  assert.equal(page.deviceSpeech.utterances[0].text, DOC_BLOCKS[0]);
  // The first block over, the count moves with the voice: a segment a block, as a cloud read's are.
  page.deviceSpeech.utterances[0].end();
  await page.settle();
  assert.equal(page.el("read-steer-count").text(), "2 of 3", "the count did not move to the second block");
  await sayAllUtterances(page);
  const said = page.deviceSpeech.utterances.map((one) => one.text);
  for (const text of said) {
    assert.ok(Array.from(text).length <= 180, `an utterance overruns the device chunk size: ${text.length}`);
    assert.ok(!(/hello/.test(text) && /Middle/.test(text)), "two blocks were merged into one utterance");
    assert.ok(!(/Middle/.test(text) && /goodbye/.test(text)), "two blocks were merged into one utterance");
  }
  assert.equal(said.join(" "), DOC_BLOCKS.join(" ").replace(/\s+/g, " ").trim(),
    "what was said is not the document, block by block");
  assert.ok(said.length > DOC_BLOCKS.length, "the long block was not cut into utterances of its own");
  assert.deepEqual(page.dismissCalls, [], "a document heard to its end archived something");
  assert.equal(playingId(page), null, "the read outlived its last block");
  assert.equal(ownerReadState(page), "ready");
  assert.equal(page.el("read-steer").hidden, true, "the strip outlived the read");
});

test("`#1039 documents-read-parity`: a document read from a block starts there and says nothing before it", async () => {
  const page = devicePage();
  await signIn(page);
  await showDiscord(page, [message({ content: "a message that is never read" })]);
  await readDocumentNow(page, { key: "notes", texts: DOC_BLOCKS }, { part: 0, block: 1 });
  assert.equal(page.el("read-steer-count").text(), "2 of 3");
  assert.match(page.deviceSpeech.utterances[0].text, /^Middle block/, "the read did not start at its block");
  await sayAllUtterances(page);
  assert.ok(!page.deviceSpeech.utterances.some((one) => /hello/.test(one.text)),
    "a block before the one asked for was said");
  assert.deepEqual(page.dismissCalls, []);
});

test("`#1039 documents-read-parity`: a document cued held says nothing until Resume speaks its block", async () => {
  const page = devicePage();
  await signIn(page);
  await showDiscord(page, [message({ content: "a message that is never read" })]);
  await readDocumentNow(page, { key: "notes", texts: DOC_BLOCKS }, { part: 0, block: 2, hold: true });
  assert.equal(page.deviceSpeech.utterances.length, 0, "a cued document spoke");
  assert.equal(page.deviceSpeech.cancellations, 0, "cueing the document touched the engine");
  assert.equal(page.el("read-steer-count").text(), "3 of 3");
  assert.equal(page.el("read-aloud-label").text(), "Resume", "the cued read is not held");
  assert.equal(ownerPending(page), null, "a cued read is still pending");
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(page.deviceSpeech.utterances.length, 1, "Resume said nothing");
  assert.equal(page.deviceSpeech.utterances[0].text, DOC_BLOCKS[2], "Resume did not speak the cued block");
  await sayAllUtterances(page);
  assert.deepEqual(page.dismissCalls, []);
  assert.equal(ownerReadState(page), "ready");
});

test("`#1039 documents-read-parity`: pausing a document stops at its chunk and Resume says that chunk again", async () => {
  const page = devicePage();
  await signIn(page);
  await showDiscord(page, [message({ content: "a message that is never read" })]);
  await readDocumentNow(page, { key: "notes", texts: DOC_BLOCKS });
  page.deviceSpeech.utterances[0].end();
  await page.settle();
  const heldChunk = page.deviceSpeech.utterances.at(-1).text;
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(page.deviceSpeech.pauses, 0, "Pause asked the engine for its own pause");
  assert.equal(page.deviceSpeech.cancellations, 1, "Pause did not stop the device voice");
  assert.equal(page.el("read-aloud-label").text(), "Resume");
  assert.equal(page.el("read-react").disabled, true, "a held document offers a React on nothing");
  page.deviceSpeech.utterances.at(-1).end();
  await page.settle();
  assert.deepEqual(page.dismissCalls, [], "the stopped chunk's end archived the held read");
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(page.deviceSpeech.utterances.at(-1).text, heldChunk, "Resume did not say the held chunk again");
  await sayAllUtterances(page);
  assert.deepEqual(page.dismissCalls, [], "a resumed document archived something at its end");
});

test("`#1039 documents-read-parity`: asking for the document already playing stops it, as a second tap stops a message", async () => {
  const page = devicePage();
  await signIn(page);
  await showDiscord(page, [message({ content: "a message that is never read" })]);
  await readDocumentNow(page, { key: "notes", texts: DOC_BLOCKS });
  assert.equal(page.deviceSpeech.utterances.length, 1, "the premise: nothing is being said");
  const cancellations = page.deviceSpeech.cancellations;
  await readDocumentNow(page, { key: "notes", texts: DOC_BLOCKS });
  await page.settle();
  assert.equal(playingId(page), null, "the second ask left the document playing");
  assert.equal(page.deviceSpeech.utterances.length, 1, "the second ask started the document again");
  assert.ok(page.deviceSpeech.cancellations > cancellations, "the second ask did not stop the voice");
  assert.equal(page.el("read-steer").hidden, true, "the strip outlived the stopped read");
  assert.deepEqual(page.dismissCalls, []);
});

test("`#1039 documents-read-parity`: a document and a message take the voice from each other, one at a time", async () => {
  const page = devicePage();
  await signIn(page);
  const rows = await inReadingMode(page, [
    message({ id: "1000000000000000001", content: "First message words here.", timestamp: "2026-08-19T14:00:00Z" }),
    message({ id: "1000000000000000002", author_id: "1000000000000000012", content: "Second message words here.", timestamp: "2026-08-19T14:01:00Z" }),
  ]);
  await rows[0].dispatch("click", {});
  await page.settle();
  assert.match(page.deviceSpeech.utterances.at(-1).text, /First message/, "the premise: no message is being read");
  const cancellations = page.deviceSpeech.cancellations;
  await readDocumentNow(page, { key: "notes", texts: DOC_BLOCKS });
  assert.ok(page.deviceSpeech.cancellations > cancellations, "starting the document left the message speaking");
  assert.match(page.deviceSpeech.utterances.at(-1).text, /Opening block/, "the document did not take the voice");
  assert.equal(playingId(page), "doc:notes");
  assert.equal(rowState(page, 0).reading, "false", "the stopped message still looks read aloud");
  const beforeSecond = page.deviceSpeech.cancellations;
  await page.el("discord-log").children[1].dispatch("click", {});
  await page.settle();
  assert.ok(page.deviceSpeech.cancellations > beforeSecond, "starting a message left the document speaking");
  assert.match(page.deviceSpeech.utterances.at(-1).text, /Second message/, "the message did not take the voice back");
  // The strip is the message's now, React alone (`#828`): the document's count is gone from it.
  assert.equal(page.el("read-steer-count").text(), "", "the document's count outlived its read");
  assert.ok(page.el("read-steer").hasAttribute("data-react-only"), "the strip is not the message's own");
  assert.deepEqual(page.prepareCalls, [], "the exchange prepared channel speech for the document");
  assert.deepEqual(page.speakCalls, []);
  assert.deepEqual(page.dismissCalls, [], "either stopped read was archived");
});

test("`#1039 documents-read-parity`: the arrows and the media keys steer a device document, claimed only past one block", async () => {
  const page = devicePage();
  page.enableMediaSession();
  await signIn(page);
  await showDiscord(page, [message({ content: "a message that is never read" })]);
  await readDocumentNow(page, { key: "notes", title: "Field Notes", texts: DOC_BLOCKS });
  const session = page.mediaSession;
  assert.deepEqual(Object.keys(session.handlers).sort(), ["nexttrack", "pause", "play", "previoustrack", "stop"],
    "a document of several blocks holds no media keys");
  assert.equal(session.metadata.title, "Field Notes", "the lock screen does not name the document");
  assert.equal(session.playbackState, "playing");
  await page.el("read-next").click();
  await page.settle();
  assert.equal(page.el("read-steer-count").text(), "2 of 3", "Next did not move the document");
  assert.match(page.deviceSpeech.utterances.at(-1).text, /^Middle block/);
  session.handlers.nexttrack();
  await page.settle();
  assert.equal(page.el("read-steer-count").text(), "3 of 3", "the media Next did not move the document");
  session.handlers.previoustrack();
  await page.settle();
  assert.equal(page.el("read-steer-count").text(), "2 of 3", "the media Previous did not move the document");
  await page.el("read-prev").click();
  await page.settle();
  assert.equal(page.el("read-steer-count").text(), "1 of 3", "Previous did not move the document");
  assert.match(page.deviceSpeech.utterances.at(-1).text, /Opening block/);
  // Every move was the owner's own rebuild: no channel speech was prepared or fetched for any of them.
  assert.deepEqual(page.prepareCalls, [], "steering the document prepared channel speech");
  assert.deepEqual(page.speakCalls, []);
  session.handlers.pause();
  await page.settle();
  assert.equal(session.playbackState, "paused");
  assert.equal(page.el("read-aloud-label").text(), "Resume", "a media pause left the Read button saying Pause");
  session.handlers.play();
  await page.settle();
  assert.equal(session.playbackState, "playing");
  assert.match(page.deviceSpeech.utterances.at(-1).text, /Opening block/, "a media Play did not say the held chunk again");
  await sayAllUtterances(page);
  assert.equal(session.playbackState, "none", "the media session outlived the document");
  assert.equal(session.handlers.nexttrack, null, "the page kept the media keys after the document");
  assert.equal(session.metadata, null);
  assert.deepEqual(page.dismissCalls, []);

  // One block: nowhere for the keys to steer to, none claimed, and no title of its own to show.
  const single = devicePage();
  single.enableMediaSession();
  await signIn(single);
  await showDiscord(single, [message({ content: "a message that is never read" })]);
  await readDocumentNow(single, { key: "short", texts: ["The whole short document in one block."] });
  assert.deepEqual(Object.keys(single.mediaSession.handlers), [], "a one-block document claimed the media keys");
  assert.equal(single.mediaSession.metadata, null);
  await sayAllUtterances(single);
  await readDocumentNow(single, { key: "pair", texts: ["First of two blocks here.", "Second of two blocks here."] });
  assert.equal(single.mediaSession.metadata.title, "Reading a document",
    "an untitled document is not named as one on the lock screen");
  await sayAllUtterances(single);
});

test("`#1039 documents-read-parity`: Next on the last block and the natural end archive nothing and go nowhere, Autoplay or not", async () => {
  const page = devicePage(undefined, new Map([["vibe-talk.voice.autoplay", "1"]]));
  await signIn(page);
  await inReadingMode(page, [
    message({ id: "1000000000000000001", content: "An unread message waits below.", timestamp: "2026-08-19T14:00:00Z" }),
    message({ id: "1000000000000000002", author_id: "1000000000000000012", content: "Another unread message waits.", timestamp: "2026-08-19T14:01:00Z" }),
  ]);
  const twoBlocks = ["First document block to finish.", "Last document block to finish."];
  await readDocumentNow(page, { key: "notes", texts: twoBlocks });
  await page.el("read-next").click();
  await page.settle();
  assert.equal(page.el("read-steer-count").text(), "2 of 2", "the premise: the read is not on its last block");
  assert.equal(page.el("read-next").disabled, false, "Next is not offered on the document's last block, where it finishes the read");
  const spoken = page.deviceSpeech.utterances.length;
  await page.el("read-next").click();
  await page.settle();
  assert.equal(playingId(page), null, "Next on the last block left the document playing");
  assert.equal(page.deviceSpeech.utterances.length, spoken, "finishing the document read something after it");
  assert.deepEqual(page.dismissCalls, [], "finishing the document archived a message");
  assert.equal(ownerReadState(page), "ready");
  assert.equal(page.el("read-steer").hidden, true);
  // And heard to its end the ordinary way, with unread messages still waiting below it.
  await readDocumentNow(page, { key: "notes", texts: twoBlocks });
  await sayAllUtterances(page);
  assert.ok(!page.deviceSpeech.utterances.some((one) => /unread message/.test(one.text)),
    "the document's end went on to a message");
  assert.deepEqual(page.dismissCalls, [], "the document's end archived a message");
  assert.equal(ownerReadState(page), "ready");
});

test("`#1039 documents-read-parity`: a device document prepared in blocks skips the blocks that say nothing", async () => {
  const page = devicePage();
  await signIn(page);
  await showDiscord(page, [message({ content: "a message that is never read" })]);
  const entry = { url: "/api/v1/speech/ticket-for-doc-notes", until: { mono: 9007199254740991, wall: 9007199254740991 },
    blocks: [{ kind: "paragraph", spoken: true, chars: 30 }, { kind: "code", spoken: false, chars: 90 },
      { kind: "paragraph", spoken: true, chars: 32 }] };
  const texts = ["Spoken opening of the document.", "CODE THAT MUST NOT BE SAID ALOUD", "Spoken closing of the document."];
  await readDocumentNow(page, { key: "notes", texts, entry });
  assert.equal(page.el("read-steer-count").text(), "1 of 2", "the unspoken block still counts as a part");
  await sayAllUtterances(page);
  assert.ok(!page.deviceSpeech.utterances.some((one) => /MUST NOT BE SAID/.test(one.text)),
    "a block marked unspoken was said");
  assert.deepEqual(page.prepareCalls, [], "a given entry was prepared again on the device voice");
  assert.deepEqual(page.dismissCalls, []);
});

/** Play a cloud read's element players to their ends, a block at a time, as a browser reports them. */
async function playPlayersToEnd(page, count) {
  for (let at = 0; at < count; at += 1) {
    const player = page.players[at];
    assert.ok(player, `block ${at} was never handed to a player`);
    await player.loaded();
    await player.started();
    await page.settle();
    await player.end();
    await page.settle();
  }
}

test("`#1039 documents-read-parity`: a cloud document prepares only at its own route and plays block by block", async () => {
  const page = newPage();
  page.speechBlocks["notes"] = DOC_KINDS;
  await signIn(page);
  await showDiscord(page, [message({ content: "a message that is never read" })]);
  await readDocumentNow(page, { key: "notes", title: "Notes", texts: DOC_BLOCKS });
  assert.deepEqual(prepareRequests(page), ["POST /api/v1/documents/notes/speech/prepare"],
    "the document prepared anywhere but its own route");
  assert.equal(page.prepareCalls.length, 1);
  assert.equal(page.prepareCalls[0].ids, undefined, "the document's prepare named channel messages");
  assert.equal(page.prepareCalls[0].speed, null, "an unset pace was not the voice's own");
  assert.deepEqual(page.speakCalls, [], "the document fetched channel speech");
  assert.equal(playingId(page), "doc:notes");
  assert.equal(playingKind(page), "document");
  assert.equal(page.el("read-steer-count").text(), "1 of 3");
  for (let at = 0; at < 3; at += 1) {
    const player = page.players[at];
    assert.ok(player, `block ${at} was never handed to a player`);
    assert.match(player.url, /^\/api\/v1\/speech\/ticket-for-doc-notes\?selection=tap-/,
      "a block was not asked for under the document's ticket and one selection");
    assert.equal(blockOf(player.url), String(at), "the blocks were not asked for in order");
    assert.equal(selectionOf(player.url), selectionOf(page.players[0].url),
      "the blocks of one document read under two selections");
    await player.loaded();
    await player.started();
    await page.settle();
    assert.equal(page.el("read-steer-count").text(), `${at + 1} of 3`);
    await player.end();
    await page.settle();
  }
  assert.deepEqual(page.dismissCalls, [], "a cloud document heard to its end archived something");
  assert.equal(playingId(page), null);
  assert.equal(ownerReadState(page), "ready");
  assert.equal(page.el("read-steer").hidden, true, "the strip outlived the read");
});

test("`#1039 documents-read-parity`: a document stopped while its cloud prepare is in flight builds no player", async () => {
  const page = newPage();
  page.speechBlocks["notes"] = DOC_KINDS;
  let release = () => {};
  page.prepareHold = () => new Promise((resolve) => { release = resolve; });
  await signIn(page);
  await showDiscord(page, [message({ content: "a message that is never read" })]);
  const asking = readDocumentNow(page, { key: "notes", texts: DOC_BLOCKS });
  await page.settle();
  assert.equal(ownerPending(page), "doc:notes", "the premise: the document is not pending");
  assert.equal(page.players.length, 0, "the premise: a player exists before the prepare answers");
  // The second ask, while the first is still pending, is its abort, as a second tap is a message's.
  await readDocumentNow(page, { key: "notes", texts: DOC_BLOCKS });
  release();
  await asking;
  await page.settle();
  assert.equal(page.players.length, 0, "the aborted prepare still built a player");
  assert.equal(playingId(page), null);
  assert.equal(ownerPending(page), null);
  assert.equal(page.prepareCalls.length, 1, "the aborting ask prepared again on its way out");
  assert.deepEqual(page.dismissCalls, []);
});

test("`#1039 documents-read-parity`: a cloud document the voice refuses is offered by the device voice, replaying its texts", async () => {
  const page = newPage();
  page.enableDeviceSpeech();
  page.prepareFails = true;
  await signIn(page);
  await showDiscord(page, [message({ content: "a message that is never read" })]);
  await readDocumentNow(page, { key: "notes", texts: DOC_BLOCKS });
  await page.settle();
  assert.equal(page.players.length, 0, "the refused document built a player");
  assert.equal(page.deviceSpeech.utterances.length, 0, "the refused document fell back unasked");
  assert.notEqual(page.el("error").textContent, "", "the refusal said nothing");
  assert.equal(page.el("read-on-device").hidden, false, "the device voice was not offered");
  assert.equal(ownerReadState(page), "failed");
  await page.el("read-on-device").click();
  await page.settle();
  assert.equal(page.deviceSpeech.utterances.length, 1, "Read with device voice said nothing");
  assert.equal(page.deviceSpeech.utterances[0].text, DOC_BLOCKS[0], "the device voice did not replay the document");
  assert.equal(playingId(page), "doc:notes");
  await sayAllUtterances(page);
  assert.equal(page.deviceSpeech.utterances.map((one) => one.text).join(" "),
    DOC_BLOCKS.join(" ").replace(/\s+/g, " ").trim(), "the fallback did not say the whole document");
  assert.deepEqual(page.dismissCalls, [], "the fallback archived something at its end");
  assert.deepEqual(prepareRequests(page), ["POST /api/v1/documents/notes/speech/prepare"],
    "the fallback prepared channel speech");
});

test("`#1039 documents-read-parity`: a held cloud document past its ticket prepares the document again at its block", async () => {
  const page = newPage();
  page.speechBlocks["notes"] = DOC_KINDS;
  await signIn(page);
  await showDiscord(page, [message({ content: "a message that is never read" })]);
  await readDocumentNow(page, { key: "notes", texts: DOC_BLOCKS });
  await page.el("read-next").click();
  await page.settle();
  assert.equal(page.el("read-steer-count").text(), "2 of 3", "the premise: the read is not on its second block");
  assert.equal(page.prepareCalls.length, 1, "the jump prepared again instead of reusing its ticket");
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(page.el("read-aloud-label").text(), "Resume", "the premise: the read is not held");
  page.speechTicketSuffix = "-again";
  page.setClock(page.clock() + page.speechTicketTtlSeconds * 1000 + 1_000);
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(page.prepareCalls.length, 2, "the resume on an ended ticket prepared nothing again");
  assert.ok(page.prepareCalls.every((call) => call.ids === undefined),
    "the resume prepared channel speech for a document");
  assert.deepEqual(prepareRequests(page),
    ["POST /api/v1/documents/notes/speech/prepare", "POST /api/v1/documents/notes/speech/prepare"]);
  const resumed = page.players.at(-1);
  assert.match(resumed.url, /-again\?/, `the resume played the ticket that had ended: ${resumed.url}`);
  assert.equal(blockOf(resumed.url), "1", "the resume did not restart the held block");
  assert.equal(page.el("read-steer-count").text(), "2 of 3");
  assert.deepEqual(page.dismissCalls, []);
});

test("`#1039 documents-read-parity`: a cloud document cut off prepares the document again and carries on from its block", async () => {
  const page = newPage();
  page.enableStreamedAudio();
  page.enableAbort();
  page.speechBlocks["notes"] = DOC_KINDS;
  await signIn(page);
  await showDiscord(page, [message({ content: "a message that is never read" })]);
  await readDocumentNow(page, { key: "notes", texts: DOC_BLOCKS });
  await page.el("read-next").click();
  await page.settle();
  assert.equal(page.el("read-steer-count").text(), "2 of 3", "the premise: the read is not on its second block");
  page.audioStreams.at(-1).controller.bytes(joined(wavHeader(1000, 1), pcm(0x2000, 0x2000)));
  await page.settle();
  page.speechTicketSuffix = "-after-restart";
  page.audioStreams.at(-2).controller.fail();
  await page.settle();
  assert.match(page.el("status").textContent, /cut off; trying again/);
  assert.equal(ownerPending(page), "doc:notes", "the wait does not hold the document as coming back");
  assert.equal(page.expireTimers(SPEECH_PIECES.READ_RECOVERY_WAITS_MS[0]), 1, "nothing waited to try again");
  await page.settle();
  assert.equal(page.prepareCalls.length, 2, "the recovery did not prepare again");
  assert.ok(page.prepareCalls.every((call) => call.ids === undefined),
    "the recovery prepared channel speech for a document");
  const resumed = page.audioStreams.at(-1);
  assert.match(resumed.url, /-after-restart\?/, `the recovery played a ticket from before the cut: ${resumed.url}`);
  assert.equal(blockOf(resumed.url), "1", "the recovery did not carry on from the block it was cut off in");
  assert.equal(page.el("read-steer-count").text(), "2 of 3");
  assert.deepEqual(page.dismissCalls, []);
});

test("`#1039 documents-read-parity`: a cloud document handed its entry plays it as given, preparing nothing", async () => {
  const page = newPage();
  await signIn(page);
  await showDiscord(page, [message({ content: "a message that is never read" })]);
  const entry = { url: "/api/v1/speech/ticket-for-doc-given", until: { mono: 9007199254740991, wall: 9007199254740991 },
    blocks: [{ kind: "paragraph", spoken: true }, { kind: "paragraph", spoken: true }] };
  await readDocumentNow(page, { key: "given", texts: ["Given first block here.", "Given second block here."], entry });
  assert.deepEqual(page.prepareCalls, [], "a given entry was prepared again");
  assert.deepEqual(prepareRequests(page), []);
  assert.match(page.players[0].url, /^\/api\/v1\/speech\/ticket-for-doc-given\?selection=tap-.*&block=0&reason=tap$/,
    "the given ticket was not the one played");
  assert.equal(page.el("read-steer-count").text(), "1 of 2");
  await playPlayersToEnd(page, 2);
  assert.deepEqual(page.dismissCalls, [], "the given entry's read archived something at its end");
  assert.equal(ownerReadState(page), "ready");
});

test("`#2266 vibe-talk-doc-reader-navigator-campaign`: a seek inside the standing document jumps on its retained entry, held where held, at its offset's piece", async () => {
  const page = newPage();
  await signIn(page);
  await showDiscord(page, [message({ content: "a message that is never read" })]);
  const texts = [
    "Jump opening block here.",
    "Jump middle first sentence stays here with enough plain words after it to carry the "
      + "piece rule past its sixty word line so the server and the page both cut this block "
      + "in two pieces at its sentence ends exactly as they always have done before now. "
      + "Jump middle second sentence follows on with enough plain words of its own to stand "
      + "as the second piece of the same block when the balancing rule weighs the two "
      + "sentences against each other and keeps each one whole at the cut it chooses here.",
    "Jump closing block here.",
  ];
  // The middle block is spoken in two pieces: listed 1 and 2, both of element 1.
  const entry = { url: "/api/v1/speech/ticket-for-doc-jump", until: { mono: 9007199254740991, wall: 9007199254740991 },
    blocks: [
      { kind: "paragraph", spoken: true, element: 0, piece: 0, pieces: 1 },
      { kind: "paragraph", spoken: true, element: 1, piece: 0, pieces: 2 },
      { kind: "paragraph", spoken: true, element: 1, piece: 1, pieces: 2 },
      { kind: "paragraph", spoken: true, element: 2, piece: 0, pieces: 1 },
    ] };
  const doc = { key: "jumpdoc", texts, kinds: ["paragraph", "paragraph", "paragraph"], entry };
  await readDocumentNow(page, doc);
  assert.equal(page.el("read-steer-count").text(), "1 of 3", "the count does not count model blocks");
  assert.deepEqual(page.prepareCalls, [], "the given entry was prepared again");
  // A seek to the last model block jumps on the retained entry: no new
  // prepare, and the player asked for is its listed piece (block 3).
  await readDocumentNow(page, doc, { part: 0, block: 2 });
  await page.settle();
  assert.deepEqual(page.prepareCalls, [], "a seek inside the standing document prepared again");
  assert.equal(page.el("read-steer-count").text(), "3 of 3", "the seek did not land on the last block");
  assert.equal(blockOf(page.players.at(-1).url), "3", "the jump did not play the last block's piece");
  // Held, a seek by offset cues its piece held: the middle block's
  // second sentence is listed block 2, and nothing is said until Resume.
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(page.el("read-aloud-label").text(), "Resume", "the premise: the read is not held");
  const playersBefore = page.players.length;
  await readDocumentNow(page, doc, { part: 0, block: 1, offset: texts[1].indexOf("Jump middle second") });
  await page.settle();
  assert.equal(page.el("read-aloud-label").text(), "Resume", "a held seek started the voice");
  assert.equal(page.el("read-steer-count").text(), "2 of 3", "the held seek did not cue the middle block");
  assert.ok(page.players.length > playersBefore, "the held seek built no player for its piece");
  assert.equal(blockOf(page.players.at(-1).url), "2", "the offset seek did not cue its sentence's piece");
  assert.deepEqual(page.prepareCalls, [], "a held seek prepared again");
});

// --- `#1039 documents-read-parity` stage 3: the reader reads through the owner ------------------
//
// The Documents reader's Read no longer queues raw device speech of its own: it hands the shared
// read-aloud owner one document ({key, title, texts} from the retained open document), so the
// strip, the device/cloud toggle, the pace, Next/Prev and the media keys are the messages' own.
// These drive the real page path a reader takes: Documents list, card, reader, the bar's Read.

const WIRE_BLOCKS = [
  "Opening block of the document says hello.",
  "Middle block of the document says more.",
  "Closing block of the document says goodbye.",
];

/** Sign in, switch to Documents and open the one seeded document in the reader. */
async function openWiredDocument(page) {
  page.documents = [{
    key: "field-notes", title: "Field notes",
    content: WIRE_BLOCKS.join("\n\n") + "\n", outline: [],
    // Explicitly unmentioned (`#3417`): an unplaced fixture document now
    // stands in the first channel, and React's nowhere-to-post case
    // needs a document no message mentions. All still lists it.
    mentions: [],
  }];
  await signIn(page);
  await enterDocs(page);
  let card;
  for (let tries = 0; tries < 10 && !card; tries += 1) {
    await page.settle();
    card = page.el("documents-list").querySelectorAll(".doc-card")[0];
  }
  assert.ok(card, "fixture: no document card was drawn");
  await card.click();
  await page.settle();
  assert.equal(page.el("docs-reader").hidden, false, "fixture: the reader did not open");
}

test("`#1039 documents-read-parity` stage 3: the reader's Read starts an owner document read on the device voice", async () => {
  const page = devicePage();
  await openWiredDocument(page);
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(playingId(page), "doc:field-notes", "Read did not start the owner's document read");
  assert.equal(playingKind(page), "document");
  assert.equal(page.el("read-steer-count").text(), "1 of 3", "the strip does not count the document's blocks");
  assert.equal(page.deviceSpeech.utterances.length, 1, "the device voice said nothing, or queued the document raw");
  assert.equal(page.deviceSpeech.utterances[0].text, WIRE_BLOCKS[0]);
  assert.deepEqual(prepareRequests(page), [], "a device document read prepared speech");
  assert.equal(page.players.length, 0, "a device document read built an audio player");
  // `#1505 documents-read-controls-highlight-tap`: while the read stands
  // the pane stands with it — its Read and pace are the read's transport;
  // the channel's archive filter does not follow into Documents.
  assert.equal(page.el("control-pane").hidden, false, "the call pane leaves during the document read");
  assert.equal(page.el("read-aloud").hidden, false, "the pane's Read does not follow the open reader");
  assert.equal(page.el("read-speed").hidden, false, "the pane's pace does not follow the open reader");
  assert.equal(page.el("todo-filter").hidden, true, "the channel's archive filter followed into Documents");
  // Stop ends the read, saying nothing new (`#2003`: the bar's Stop, as
  // the header Read's second-press toggle is gone with that button).
  await page.el("read-aloud-stop").click();
  await page.settle();
  assert.equal(playingId(page), null, "Stop left the document playing");
  assert.equal(page.deviceSpeech.utterances.length, 1, "a second Read started the document again");
  assert.equal(page.el("read-steer").hidden, true, "the strip outlived the stopped read");
  // And a fresh Read heard to its end finishes clean, archiving nothing.
  await page.el("read-aloud").click();
  await page.settle();
  await sayAllUtterances(page);
  assert.equal(playingId(page), null, "the read outlived its last block");
  assert.deepEqual(page.dismissCalls, [], "a document heard to its end archived something");
  assert.equal(ownerReadState(page), "ready");
  assert.equal(page.el("read-steer").hidden, true, "the strip outlived the read");
});

test("`#1505 documents-read-controls-highlight-tap`: a document read pauses and resumes from the pane", async () => {
  const page = devicePage();
  await openWiredDocument(page);
  // `#1515 page-update-reload-loses-controls`: the pane is the reader's
  // transport in every reader state, so it already stands here — a reload
  // reopens the reader with no read standing, and must find it standing.
  assert.equal(page.el("control-pane").hidden, false, "the pane does not stand with the open reader before any read");
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(playingKind(page), "document");
  assert.equal(page.el("control-pane").hidden, false, "the pane does not stand with the document read");
  assert.equal(page.el("read-aloud").hidden, false, "the pane's Read is not offered in the reader");
  assert.equal(page.el("read-speed").hidden, false, "the pane's pace is not offered in the reader");
  assert.equal(page.el("read-aloud-label").text(), "Pause", "the pane's Read does not say Pause over a document read");
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(page.pure("readAloudOwner().nowPlaying ? readAloudOwner().nowPlaying.paused : null"), true,
    "the pane's Pause did not hold the document read");
  assert.equal(page.el("read-aloud-label").text(), "Resume", "the held read does not say Resume");
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(page.pure("readAloudOwner().nowPlaying ? readAloudOwner().nowPlaying.paused : null"), false,
    "Resume did not carry the document read on");
  assert.equal(page.el("read-aloud-label").text(), "Pause");
  // The read stopped; the pane stands on with the reader (`#1515`): it is
  // the transport that starts the next read, and the reader keeps it.
  await page.el("read-aloud-stop").click();
  await page.settle();
  assert.equal(playingId(page), null, "the premise: the read did not stop");
  assert.equal(page.el("control-pane").hidden, false, "the pane left with the stopped read while the reader stands");
});

test("`#1515 page-update-reload-loses-controls`: a reload reopens the reader with its transport standing, and the list without it", async () => {
  const page = devicePage();
  await openWiredDocument(page);
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(playingId(page), "doc:field-notes", "the premise: no document read stands before the reload");
  assert.equal(page.el("control-pane").hidden, false, "the premise: the pane does not stand with the read");
  // A reload over the same storage, at the reader's own deep link: the
  // reader reopens, no read can have survived, and the pane — the
  // transport that starts the next read — stands with the reader.
  const again = newPage(page.storage, SCRIPT, (p) => {
    p.documents = [{
      key: "field-notes", title: "Field notes",
      content: WIRE_BLOCKS.join("\n\n") + "\n", outline: [],
    }];
    p.setAddress({ search: "?v=docs&d=field-notes" });
  });
  again.readAloud = DEVICE_SPEECH;
  again.enableDeviceSpeech();
  await signIn(again);
  await again.settle();
  assert.equal(again.tab(), "docs", "the reload did not reopen on Documents");
  assert.equal(again.el("docs-reader").hidden, false, "the reload did not reopen the reader");
  assert.equal(playingId(again), null, "a document read survived the reload");
  assert.equal(again.el("control-pane").hidden, false, "the reload left the reopened reader with no controls bar");
  assert.equal(again.el("read-aloud").hidden, false, "the reopened reader offers no Read in its bar");
  assert.equal(again.el("read-speed").hidden, false, "the reopened reader offers no pace in its bar");
  // The Documents list is not the reader: no pane there, as before.
  const listed = newPage(page.storage, SCRIPT, (p) => {
    p.documents = [{
      key: "field-notes", title: "Field notes",
      content: WIRE_BLOCKS.join("\n\n") + "\n", outline: [],
    }];
    p.setAddress({ search: "?v=docs" });
  });
  listed.readAloud = DEVICE_SPEECH;
  listed.enableDeviceSpeech();
  await signIn(listed);
  await listed.settle();
  assert.equal(listed.tab(), "docs", "the list reload did not open on Documents");
  assert.equal(listed.el("docs-reader").hidden, true, "the premise: the list reload opened a reader");
  assert.equal(listed.el("control-pane").hidden, true, "the Documents list grew a control pane");
});

test("`#1039 documents-read-parity` stage 3: the reader's Read prepares a cloud document only at its own route", async () => {
  const page = newPage();
  page.speechBlocks["field-notes"] = DOC_KINDS;
  await openWiredDocument(page);
  await page.el("read-aloud").click();
  await page.settle();
  assert.deepEqual(prepareRequests(page), ["POST /api/v1/documents/field-notes/speech/prepare"],
    "the reader's read prepared anywhere but the document's route");
  assert.deepEqual(page.speakCalls, [], "the reader's read fetched channel speech");
  assert.equal(playingId(page), "doc:field-notes");
  assert.equal(playingKind(page), "document");
  assert.equal(page.el("read-steer-count").text(), "1 of 3");
  await playPlayersToEnd(page, 3);
  assert.deepEqual(page.dismissCalls, [], "a cloud document heard to its end archived something");
  assert.equal(playingId(page), null);
  assert.equal(ownerReadState(page), "ready");
});

test("`#2004 vibe-talk-read-highlight-missing`: the bottom-bar Read is the open document's read, with its navigator and Pause", async () => {
  const page = devicePage();
  await openWiredDocument(page);
  // Before: the bar's Read only armed channel reading mode, so the document
  // never read and nothing lit. Now it starts the document's own read.
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(playingId(page), "doc:field-notes", "the bottom-bar Read did not start the open document's read");
  assert.equal(playingKind(page), "document");
  assert.equal(page.deviceSpeech.utterances.length, 1, "the bottom-bar Read said nothing");
  assert.equal(page.deviceSpeech.utterances[0].text, WIRE_BLOCKS[0], "the bottom-bar Read did not start at the document's first block");
  assert.equal(page.el("read-aloud-label").text(), "Pause", "Pause does not stand beside the playing document read");
  assert.equal(page.el("read-aloud-stop").hidden, false, "Stop does not stand beside the playing document read");
  assert.equal(page.el("doc-nav").hidden, false, "the two-level navigator does not stand while the document plays");
  await page.el("read-aloud-stop").click();
  await page.settle();
  assert.equal(playingId(page), null, "Stop left the document playing");
});

test("`#2006 vibe-talk-documents-react`: React in the reader quotes the lit block and posts in the last mention's thread", async () => {
  const page = devicePage();
  page.documents = [{
    key: "field-notes", title: "Field notes",
    content: WIRE_BLOCKS.join("\n\n") + "\n", outline: [],
    mentions: [{ channel_id: "100000000000000001", message_id: "9001", thread_id: "9001", posted_ms: 100, author: "Ada", label: null }],
  }];
  await signIn(page);
  await enterDocs(page);
  let card;
  for (let tries = 0; tries < 10 && !card; tries += 1) {
    await page.settle();
    card = page.el("documents-list").querySelectorAll(".doc-card")[0];
  }
  assert.ok(card, "fixture: no document card was drawn");
  await card.click();
  await page.settle();
  assert.equal(page.el("doc-jumps").hidden, false, "the jump buttons do not stand in the reader's toolbar");
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(playingId(page), "doc:field-notes", "the premise: the document is not playing");
  assert.equal(page.el("read-react").disabled, false, "React waits through a document read that offers it");
  await page.el("read-react").click();
  await page.settle();
  assert.equal(page.el("quick-reply").hidden, false, "React opened no reply for the document");
  assert.equal(page.el("quick-reply-quote").text(), WIRE_BLOCKS[0],
    "the reply does not quote the block being read");
  assert.match(page.el("quick-reply-state").text(), /thread of the last mention/,
    "the context line does not name where Send will post");
  page.el("quick-reply-text").value = "Following up from the reader.";
  await page.el("quick-reply-send").click();
  await page.settle();
  const posts = page.requests.filter((one) => one.includes("/reply"));
  assert.ok(posts.some((one) => one.startsWith("POST /api/v1/channels/100000000000000001/reply")),
    `Send posted no reply in the mention's channel: ${JSON.stringify(page.requests.slice(-6))}`);
  await page.el("read-aloud-stop").click();
  await page.settle();
});

test("`#2004 vibe-talk-read-highlight-missing`: a cloud read whose cuts disagree still reports a block, never a false stop", async () => {
  const page = newPage();
  // The server's cut carries one block the drawn body does not (an issue's
  // front matter is the known case): four prepared blocks, elements 0..3,
  // against the caller's three-block model. Before the fix every report
  // was null, which the surface reads as "stopped": light off, navigator
  // gone, taps gated, under a voice still playing.
  page.speechBlocks["notes"] = [0, 1, 2, 3].map((element) => (
    { kind: "paragraph", spoken: true, chars: 20, element, piece: 0, pieces: 1 }));
  await signIn(page);
  await showDiscord(page, [message({ content: "a message that is never read" })]);
  await page.pure("(globalThis.__docReports = [], readAloudOwner().readDocument("
    + "{ key: 'notes', title: 'Notes', texts: " + JSON.stringify(DOC_BLOCKS) + ","
    + " kinds: ['paragraph', 'paragraph', 'paragraph'],"
    + " onReadingBlock: (block) => { globalThis.__docReports.push(block); } }))");
  await page.settle();
  assert.equal(playingId(page), "doc:notes", "the premise: the document is not playing");
  const player = page.players[0];
  assert.ok(player, "the cloud read built no player");
  await player.loaded();
  await player.started();
  await page.settle();
  const reports = page.pure("globalThis.__docReports");
  assert.ok(reports.length > 0, "the playing read reported no position at all");
  assert.ok(reports.every((block) => block !== null), `a playing read reported a stop that never happened: ${JSON.stringify(reports)}`);
  assert.equal(reports[0], 0, "the first report is not the first drawn block");
  await page.el("read-aloud-stop").click();
  await page.settle();
  assert.equal(playingId(page), null, "Stop left the document playing");
});

test("`#3397 frontier-top-row`: a stop or failure while nothing plays still clears the document's surface", async () => {
  // A jump reports no stop of its own, so the owner has to remember
  // which document may be standing through a prepare or a recovery
  // wait. Without that, the navigator and the block light outlived
  // every read that ended in one of those waits. The documents here are
  // the reader's own (`reader: true`, as `startReading` sends them), so
  // the strip's slot answers for the same memories at assembly: the
  // bookmark stands while a seek's reprepare is held, and a failure or
  // the re-ask cap gives the slot back to Auto instead of leaving the
  // bookmark standing over nothing.
  const reported = (page) => page.pure("globalThis.__docReports");
  const bookmarkInSlot = (page, what) => {
    assert.equal(page.el("read-bookmark").hidden, false, `${what}: the bookmark left the slot`);
    assert.equal(page.el("read-autoplay").hidden, true, `${what}: Auto stands beside the bookmark`);
  };
  const autoBackInSlot = (page, what) => {
    assert.equal(page.el("read-bookmark").hidden, true,
      `${what}: the document bookmark kept the slot`);
    assert.equal(page.el("read-autoplay").hidden, false, `${what}: Auto isn't back in the slot`);
  };
  const start = async (page) => {
    page.speechBlocks["notes"] = DOC_KINDS;
    await signIn(page);
    await showDiscord(page, [message({ content: "a message that is never read" })]);
    await page.pure("(globalThis.__docReports = [], readAloudOwner().readDocument("
      + "{ key: 'notes', title: 'Notes', texts: " + JSON.stringify(DOC_BLOCKS) + ","
      + " kinds: ['paragraph', 'paragraph', 'paragraph'], reader: true,"
      + " onReadingBlock: (block) => { globalThis.__docReports.push(block); } }))");
    await page.settle();
    assert.equal(playingId(page), "doc:notes", "the premise: the document is not playing");
  };
  const holdPastTicket = async (page) => {
    await page.el("read-next").click();
    await page.settle();
    assert.ok(reported(page).every((block) => block !== null),
      "a jump reported a stop in the middle of itself");
    await page.el("read-aloud").click();
    await page.settle();
    page.setClock(page.clock() + page.speechTicketTtlSeconds * 1000 + 1_000);
  };

  // Stop while the ended ticket prepares again.
  {
    const page = newPage();
    await start(page);
    await holdPastTicket(page);
    let release = () => {};
    page.prepareHold = () => new Promise((resolve) => { release = resolve; });
    await page.el("read-aloud").click();
    await page.settle();
    assert.equal(playingId(page), null, "the premise: something plays through the reprepare");
    // A seek in that wait isn't a read ending: the surface stands.
    bookmarkInSlot(page, "the premise, a reprepare held");
    const seeking = page.pure("readAloudOwner().readDocument("
      + "{ key: 'notes', title: 'Notes', texts: " + JSON.stringify(DOC_BLOCKS) + ","
      + " kinds: ['paragraph', 'paragraph', 'paragraph'], reader: true,"
      + " onReadingBlock: (block) => { globalThis.__docReports.push(block); } },"
      + " { part: 0, block: 0 })");
    await page.settle();
    assert.ok(reported(page).every((block) => block !== null),
      "a seek during a held prepare blanked the navigator");
    // Still held, so this is the slot under the wait itself rather than
    // one a later takeover happened to restore. The null report above
    // is what tells a kept surface from a cleared one; the slot pins
    // that the seek's rebuild carried `reader` through with it.
    assert.equal(playingId(page), null, "the premise: the seek's prepare didn't stay held");
    bookmarkInSlot(page, "a seek during a held reprepare");
    await page.el("read-aloud-stop").click();
    await page.settle();
    assert.equal(reported(page).at(-1), null, "a stop in the wait left the surface standing");
    autoBackInSlot(page, "a stop in the wait");
    release();
    await seeking;
    await page.settle();
    assert.equal(playingId(page), null, "the released prepare revived a stopped read");
  }
  // The reprepare itself fails. An awaited failure lands after the
  // jump's flag drops, so the early return does this clear.
  {
    const page = newPage();
    await start(page);
    await holdPastTicket(page);
    page.prepareFails = true;
    await page.el("read-aloud").click();
    await page.settle();
    assert.equal(reported(page).at(-1), null, "a failed reprepare left the surface standing");
    // A surface told its read is gone isn't standing either, so the
    // failure that clears it can't leave the bookmark in the slot.
    autoBackInSlot(page, "a failed reprepare");
    assert.equal(ownerReadState(page), "failed");
  }
  // Stop through a recovery wait, where no jump paint stands at all.
  {
    const page = newPage();
    page.enableStreamedAudio();
    page.enableAbort();
    await start(page);
    await page.el("read-next").click();
    await page.settle();
    page.audioStreams.at(-1).controller.bytes(joined(wavHeader(1000, 1), pcm(0x2000, 0x2000)));
    await page.settle();
    page.audioStreams.at(-2).controller.fail();
    await page.settle();
    assert.match(page.el("status").textContent, /cut off; trying again/);
    assert.equal(playingId(page), null, "the premise: something plays through the recovery wait");
    await page.el("read-aloud-stop").click();
    await page.settle();
    assert.equal(reported(page).at(-1), null, "a stop in the recovery wait left the surface standing");
  }
  // Machinery asking a last block past the re-ask cap ends the read,
  // through a jump, while its strip stands: paint, flags, surface and
  // chrome together. A direct ask wouldn't distinguish a teardown from
  // silence, since its own previous stop already sent the null.
  {
    const page = newPage();
    await signIn(page);
    await showDiscord(page, [message({ content: "a message that is never read" })]);
    const entry = { url: "/api/v1/speech/ticket-for-doc-capped",
      until: { mono: 9007199254740991, wall: 9007199254740991 }, blocks: DOC_KINDS };
    const ask = (block, reason) => page.pure("(globalThis.__docReports = globalThis.__docReports || [],"
      + " readAloudOwner().readDocument({ key: 'capped', title: 'Capped', texts: "
      + JSON.stringify(DOC_BLOCKS) + ", kinds: ['paragraph', 'paragraph', 'paragraph'], reader: true, entry: "
      + JSON.stringify(entry) + ", onReadingBlock: (block) => { globalThis.__docReports.push(block); } },"
      + ` { part: 0, block: ${block}, reason: '${reason}' }))`);
    for (let tries = 0; tries < 3; tries += 1) {
      await ask(2, "resume");
      await page.settle();
      assert.equal(playingId(page), "doc:capped", "the premise: a priming ask didn't play");
      await page.el("read-aloud-stop").click();
      await page.settle();
    }
    // A gesture elsewhere leaves the last block's count alone.
    await ask(0, "tap");
    await page.settle();
    assert.equal(playingId(page), "doc:capped");
    assert.equal(page.el("read-steer").hidden, false, "the premise: no strip stands");
    bookmarkInSlot(page, "the premise, the read the cap is about to end");
    assert.notEqual(reported(page).at(-1), null, "the premise: the surface already went");
    page.pure("readAloudOwner().jumpReading(2, 'resume')");
    await page.settle();
    assert.match(page.el("status").textContent, /too many times/, "the cap never arrived");
    assert.equal(playingId(page), null);
    assert.equal(reported(page).at(-1), null, "a capped jump left its surface standing");
    assert.equal(page.el("read-steer").hidden, true, "a capped jump left its painted strip counting");
    assert.notEqual(page.el("read-aloud-label").text(), "Pause", "Pause stands over a capped read");
    assert.equal(page.el("read-aloud-stop").hidden, true, "Stop stands over a capped read");
    // The cap drops the place flags first and then takes the ordinary
    // stop, so the bookmark goes with the strip it stood in. The held
    // resumes below reach the same cap by their own road and say the
    // same of their slot; this is the jump's.
    autoBackInSlot(page, "a capped jump");
  }
});

test("`#1039 documents-read-parity` stage 3: the bar's audio toggle is offered in Documents and picks the next read's voice", async () => {
  const page = devicePage();
  page.readAloud = { backend: "conversation", label: "Internal voice preview", playback: "audio", local_only: false, pacing: { min: 50, max: 200, step: 1, own_max: 200 } };
  page.speechBlocks["field-notes"] = DOC_KINDS;
  await openWiredDocument(page);
  const toggle = page.el("audio-source");
  assert.equal(toggle.hidden, false, "the audio source toggle is not offered over the Documents view");
  assert.equal(toggle.getAttribute("aria-checked"), "true", "the premise: the agent voice is not picked");
  await toggle.click();
  await page.settle();
  assert.equal(toggle.getAttribute("aria-checked"), "false", "the toggle did not pick the device voice");
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(page.deviceSpeech.utterances.length, 1, "the next read did not take the device voice");
  assert.equal(page.deviceSpeech.utterances[0].text, WIRE_BLOCKS[0]);
  assert.deepEqual(prepareRequests(page), [], "the device read prepared speech");
  await page.el("read-aloud-stop").click();
  await page.settle();
  assert.equal(playingId(page), null, "the premise: the device read is still playing");
  await toggle.click();
  await page.settle();
  await page.el("read-aloud").click();
  await page.settle();
  assert.deepEqual(prepareRequests(page), ["POST /api/v1/documents/field-notes/speech/prepare"],
    "the next read did not take the agent voice at the document's route");
  assert.ok(page.players.length > 0, "the agent read built no player");
  assert.equal(page.deviceSpeech.utterances.length, 1, "the agent read also spoke on the device");
  await playPlayersToEnd(page, 3);
  assert.deepEqual(page.dismissCalls, []);
});

test("`#1039 documents-read-parity` stage 3: Back stops the document's read", async () => {
  const page = devicePage();
  await openWiredDocument(page);
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(playingId(page), "doc:field-notes", "the premise: no document is being read");
  await page.el("doc-back").click();
  await page.settle();
  assert.equal(playingId(page), null, "Back left the document playing");
  assert.equal(ownerPending(page), null, "Back left the document pending");
  assert.equal(page.el("read-steer").hidden, true, "the strip outlived the stopped read");
  assert.deepEqual(page.dismissCalls, [], "stopping at Back archived something");
});

test("`#1039 documents-read-parity` stage 3: view switches stop the other kind's read and keep their own", async () => {
  const page = devicePage();
  await openWiredDocument(page);
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(playingId(page), "doc:field-notes", "the premise: no document is being read");
  // Re-entering Documents keeps its document read, unstopped and unrestarted.
  page.pure("showView('docs')");
  await page.settle();
  assert.equal(playingId(page), "doc:field-notes", "entering Documents stopped its own document read");
  assert.equal(page.deviceSpeech.utterances.length, 1, "entering Documents restarted the document");
  // Entering the channel stops the document read.
  page.pure("showView('discord')");
  await page.settle();
  assert.equal(playingId(page), null, "entering the channel left the document playing");
  assert.equal(page.el("read-steer").hidden, true, "the strip outlived the stopped read");

  // Entering Documents stops a message read, and takes the reading mode with it.
  const messagesPage = devicePage();
  await signIn(messagesPage);
  const rows = await inReadingMode(messagesPage, [
    message({ id: "1000000000000000001", content: "A message read before the switch." }),
  ]);
  await rows[0].dispatch("click", {});
  await messagesPage.settle();
  assert.equal(playingKind(messagesPage), "message", "the premise: no message is being read");
  assert.equal(messagesPage.pure("readAloudOwner().readingMode"), true, "the premise: reading mode is off");
  messagesPage.pure("showView('docs')");
  await messagesPage.settle();
  assert.equal(playingId(messagesPage), null, "entering Documents left the message playing");
  assert.equal(messagesPage.pure("readAloudOwner().readingMode"), false,
    "entering Documents kept the channel's reading mode");
  assert.deepEqual(messagesPage.dismissCalls, [], "the stopped message was archived");
});

/**
 * Give the wired reader the drawn body a browser would hold, for the `#3400` legs that read
 * the light off it. The fixture has no `innerHTML` on an ordinary element, and the Documents
 * sink is exactly that assignment (`body.innerHTML = renderDocumentMarkdown(...)`), so the
 * rendered string just sits on `#doc-body` over two fetching notices that outlived it: the
 * assignment clears nothing here, and the fixture's elements have no `remove()` for the
 * reader's own cleanup. A browser at this settled moment holds the paragraphs and nothing
 * else, which is the state stated outright below. Section numbers, the outline and a
 * standing bookmark already drew against the childless body, so a leg that wants those at
 * open can't borrow this helper and expect them. The owner's position
 * report doesn't wait for audio — a cloud read reports its first block before the player
 * starts — but the reader finds no drawn block to light, which is why no page test before
 * these could assert a document light at all. Parsing that very string with the fixture's
 * one parser keeps the page's own rendering as the source, sanitizer refusals included.
 *
 * The fixture tree also leaves `#pane-docs` out of the scroller, where web/voice.html puts
 * it beside the other panes, so the chain the page measures is restored with the body.
 * Without it every block measures at the top, the scroller has no height in Documents, and
 * a bookmark press with no report standing can only say nothing is measurable.
 */
function drawWiredDocumentBody(page) {
  const body = page.el("doc-body");
  assert.equal(typeof body.innerHTML, "string",
    "fixture: the reader drew no rendered document to materialise");
  body.replaceChildren();
  parseSanitizedHtml(body.innerHTML, body, (name) => page.createdTags.push(name));
  page.el("scroll-area").append(page.el("pane-docs"));
  page.el("pane-docs").append(page.el("docs-reader"));
  page.el("docs-reader").append(body);
  assert.deepEqual(body.querySelectorAll("p").map((block) => block.text()), WIRE_BLOCKS,
    "fixture: the drawn body isn't the document's three blocks");
}

test("`#3400 document-bookmarks`: the bookmark holds Auto's slot through pending, a recovery wait and a jump prepare that fails, and the message read after it gets Auto back", async () => {
  // The slot is the read owner's, because only the owner knows a document read stands in every
  // state it can stand in — pending before any strip exists included, where no report has gone
  // out at all. A recovery's wait and a jump's prepare keep the surface now (`#3397`: a jump
  // hasn't stopped, so its own teardown reports no null), and this walk says so out loud in both
  // windows, light and navigator standing beside the bookmark. What still tells the designs
  // apart is the failure at the end. A second arrow press during an expired ticket's prepare
  // repaints the target, and where that prepare then fails, the old early return sent no null at
  // all: the light, the navigator, the slot and the reported chunk all stood for a read that had
  // died. One walk through the real reader and then the channel catches that, where a message
  // read on a fresh page — no document ever reported there — passes under either design.
  const page = newPage();
  page.enableStreamedAudio();
  page.enableAbort();
  page.speechBlocks["field-notes"] = DOC_KINDS;
  page.speechBlocks[BLOCKED_ID] = BLOCKED_KINDS;
  await openWiredDocument(page);
  drawWiredDocumentBody(page);
  const assertDocumentSlot = (why) => {
    assert.equal(page.el("read-bookmark").hidden, false, `${why}: the bookmark is not in the strip's left slot`);
    assert.equal(page.el("read-autoplay").hidden, true, `${why}: Auto stands in a document read's strip`);
  };
  const assertMessageSlot = (why) => {
    assert.equal(page.el("read-autoplay").hidden, false, `${why}: Auto is not in the strip's left slot`);
    assert.equal(page.el("read-bookmark").hidden, true, `${why}: the document bookmark stands in the strip`);
  };
  const docLit = () => litBlock(page.el("doc-body"));
  // Every prepare this test holds open, in the order it went out (`#2058`'s held re-prepare).
  let releases = [];
  page.prepareHold = () => new Promise((resolve) => { releases.push(resolve); });

  // Pending: the payload is made, so the slot is already the document's, though no strip stands yet.
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(ownerPending(page), "doc:field-notes", "the premise: the document is not pending");
  assert.equal(releases.length, 1, "the premise: the cloud prepare is not the one held open");
  assert.equal(playingId(page), null, "the premise: something plays before the prepare answers");
  assert.equal(page.el("read-steer").hidden, true, "the premise: the strip stands before a block does");
  assertDocumentSlot("a document read still preparing");
  releases.shift()();
  page.prepareHold = null;
  await page.settle();
  assert.equal(playingId(page), "doc:field-notes", "the released prepare did not start the document");
  assert.equal(page.el("read-steer").hidden, false, "the playing document draws no strip");
  assert.equal(page.el("read-steer-count").text(), "1 of 3");
  assert.match(docLit(), /Opening block/, "the playing document lit no opening block");
  assert.equal(page.el("doc-nav").hidden, false, "the navigator does not stand while the document plays");
  assertDocumentSlot("a document read playing");

  // Cut off on its second block, as `#1039`'s document recovery above does it: the block heard has audio,
  // its successor is already asked for, and then the heard block's stream fails.
  await page.el("read-next").click();
  await page.settle();
  assert.equal(page.el("read-steer-count").text(), "2 of 3", "the premise: the read is not on its second block");
  page.audioStreams.at(-1).controller.bytes(joined(wavHeader(1000, 1), pcm(0x2000, 0x2000)));
  await page.settle();
  page.speechTicketSuffix = "-after-restart";
  page.audioStreams.at(-2).controller.fail();
  await page.settle();
  assert.match(page.el("status").textContent, /cut off; trying again/);
  assert.equal(ownerPending(page), "doc:field-notes", "the wait does not hold the document as coming back");
  assert.equal(playingId(page), null, "the premise: something plays through the recovery wait");
  // The strip is held up as it stood, surface and all: the recovery stops under the jump flag,
  // so no null reaches the reader and the block the voice was cut off in stays lit.
  assert.equal(page.el("read-steer").hidden, false, "the strip went for the wait to try again");
  assert.equal(page.el("read-steer-count").text(), "2 of 3", "the held strip lost the count it stood with");
  assert.match(docLit(), /Middle block/, "the recovery wait took the light off a read that hasn't ended");
  assert.equal(page.el("doc-nav").hidden, false, "the recovery wait blanked the navigator");
  assertDocumentSlot("the strip held through a recovery wait");
  // The page's own named wait, fired as `#487`'s tests fire it; no timer here decides an outcome.
  assert.ok(page.expireTimers(SPEECH_PIECES.READ_RECOVERY_WAITS_MS[0]) >= 1, "nothing waited to try again");
  await page.settle();
  const resumed = page.audioStreams.at(-1);
  assert.match(resumed.url, /-after-restart\?/, `the recovery played a ticket from before the cut: ${resumed.url}`);
  assert.equal(blockOf(resumed.url), "1", "the recovery did not carry on from the block it was cut off in");
  assert.equal(page.el("read-steer-count").text(), "2 of 3");
  assert.match(docLit(), /Middle block/, "the recovered read lit no middle block");
  assert.equal(page.el("doc-nav").hidden, false, "the recovered read brought no navigator back");
  assertDocumentSlot("a document read recovered");

  // Past its ticket (`#1039`'s held document does the same), a jump must prepare again before any
  // block plays. The prepare is held open and will fail, which is as long as that window lasts.
  page.setClock(page.clock() + page.speechTicketTtlSeconds * 1000 + 1_000);
  releases = [];
  page.prepareHold = () => new Promise((resolve) => { releases.push(resolve); });
  page.prepareFails = true;
  await page.el("read-next").click();
  await page.settle();
  assert.equal(releases.length, 1, "the premise: the jump did not prepare again on its ended ticket");
  assert.equal(ownerPending(page), "doc:field-notes", "the jump's prepare does not hold the document pending");
  assert.equal(playingId(page), null, "the premise: something plays while the jump prepares");
  assert.equal(page.el("read-steer").hidden, false, "the strip went for the jump's wait");
  assert.equal(page.el("read-steer-count").text(), "3 of 3", "the held strip does not say where the press asked to go");
  // The jump painted its target before the prepare went out, and its own teardown reports no
  // null (`#3397`), so the closing block stands lit with the navigator up through the wait.
  assert.match(docLit(), /Closing block/, "the jump's wait took the light off its painted target");
  assert.equal(page.el("doc-nav").hidden, false, "the jump's wait blanked the navigator");
  assertDocumentSlot("the strip held through a jump's prepare");

  // A second arrow press while that prepare is still out repaints the target it asks for. That
  // painted state is the one the failure has to take back, so the walk checks it stands.
  await page.el("read-prev").click();
  await page.settle();
  assert.equal(releases.length, 2, "the premise: the second press started no prepare of its own");
  assert.equal(ownerPending(page), "doc:field-notes", "the second jump does not hold the document pending");
  assert.equal(playingId(page), null, "the premise: something plays while the second jump prepares");
  assert.equal(page.el("read-steer-count").text(), "2 of 3", "the second press did not paint its count");
  assert.match(docLit(), /Middle block/, "the premise: the second press reported no painted block");
  assert.equal(page.el("doc-nav").hidden, false, "the premise: the painted report brought no navigator back");
  assertDocumentSlot("a jump repainted while its prepare is still out");

  // Both prepares answer with the refusal; the first is superseded, and the second ends the read.
  // Nothing was playing where it failed, which is exactly where the old early return stranded the
  // painted state, so an ordinary stop has to tell the reader its document ended anyway.
  for (const release of releases) release();
  await page.settle();
  page.prepareHold = null;
  page.prepareFails = false;
  assert.equal(playingId(page), null, "the failed jump left something playing");
  assert.equal(ownerPending(page), null, "the failed jump left the document pending");
  assert.equal(ownerReadState(page), "failed", "the premise: the prepare did not fail, it merely stopped");
  assert.notEqual(page.el("error").textContent, "", "the refusal said nothing");
  assert.equal(page.el("read-steer").hidden, true, "the strip outlived the read its jump failed");
  assert.equal(docLit(), "", "the failed jump left the painted block lit for a read that died");
  assert.equal(page.el("doc-nav").hidden, true, "the failed jump left the navigator standing");
  assertMessageSlot("the strip after a document jump failed");
  // The reported chunk itself is private, and a bookmark press is where it shows: a stranded
  // report names the painted middle block, while a cleared one falls back to the screen. The
  // reader stands at this short document's top, so the first chunk that starts there is the opening.
  assert.equal(page.el("scroll-area").scrollTop, 0, "the premise: the reader does not stand at the top");
  await page.el("doc-bookmark").click();
  await page.settle();
  const lines = page.el("doc-body").querySelectorAll(".doc-bookmark-line");
  assert.equal(lines.length, 1, "a bookmark press after the failure drew no line, or drew two");
  assert.match(lines[0].nextSibling.text(), /Opening block/,
    "a bookmark pressed after the failure named the chunk the dead jump painted, not the screen");

  // And the channel's own read, on this same page, gets Auto back with no bookmark beside it.
  const rows = await inReadingMode(page, [
    message({ id: BLOCKED_ID, content: "The run finished.\n\n- the budget landed\n- the rewrite is a draft",
      content_html: BLOCKED_HTML }),
    message({ id: "1000000000000000002", author_id: "1000000000000000012", content: "one block" }),
  ]);
  await rows[0].dispatch("click", {});
  await page.settle();
  assert.equal(playingKind(page), "message", "the premise: no message is being read");
  assert.equal(playingId(page), BLOCKED_ID);
  assert.equal(page.el("read-steer").hidden, false, "the message read draws no strip");
  assert.equal(page.el("read-steer-count").text(), "1 of 3", "the strip does not count the message's blocks");
  assert.equal(page.el("doc-nav").hidden, true, "the document's navigator followed into the message read");
  assert.equal(litBlock(page.el("discord-log").children[0]), "p:The run finished.",
    "the message read lit no block of its own");
  assertMessageSlot("a message read after a failed document jump");
});

test("`#3400 document-bookmarks`: held resumes that ask a cloud document's last block past the re-ask cap end the read outright, strip, count and bookmark slot with it", async () => {
  // The cap `#2625` put on machinery (`READ_REASK_LIMIT`) has to tear the read down where it
  // refuses the ask, and the one path that reaches it on a document isn't an ordinary one. A
  // stream that fails under a pause only marks the held read stale, so Resume jumps its held
  // block as a "resume" while the retained ticket still lives; nothing awaits between that
  // jump and the cap, which means a stop that didn't first end the pretence of a rebuild
  // would keep the painted position, the standing document and the strip exactly as a jump's
  // own teardown keeps them. A recovery can't tell the designs apart, since it prepares a
  // fresh ticket the ledger hasn't counted; a view switch doesn't stand under the jump flag,
  // and a gesture resets the count it asks under. So machinery alone spends the allowance
  // on the last block, where there's no later block for the cap to skip to.
  const page = newPage();
  page.enableStreamedAudio();
  page.enableAbort();
  page.speechBlocks["field-notes"] = DOC_KINDS;
  await openWiredDocument(page);
  drawWiredDocumentBody(page);
  const docLit = () => litBlock(page.el("doc-body"));
  const ticketOf = (url) => String(url).split("?")[0];
  // Audio for the stream just asked for, as the cloud sequence above feeds its heard block:
  // the read is playing its block, not merely waiting for a voice that never answered.
  const giveAudio = async () => {
    page.audioStreams.at(-1).controller.bytes(joined(wavHeader(1000, 1), pcm(0x2000, 0x2000)));
    await page.settle();
  };
  const assertStanding = (why) => {
    assert.equal(playingId(page), "doc:field-notes", `${why}: the premise, the document read isn't standing`);
    assert.equal(page.el("read-steer").hidden, false, `${why}: the premise, the strip isn't standing`);
    assert.equal(page.el("read-steer-count").text(), "3 of 3",
      `${why}: the premise, the read isn't on its last block`);
    assert.equal(page.pure("readAloudOwner().readingLabel()"), "reading 3 of 3",
      `${why}: the premise, the owner counts no standing read`);
    assert.equal(page.el("read-bookmark").hidden, false, `${why}: the premise, the bookmark hasn't taken the slot`);
    assert.equal(page.el("read-autoplay").hidden, true, `${why}: the premise, Auto still stands in the slot`);
  };

  // Two reader's jumps land on the closing block. The second one's gesture is what starts
  // the ledger over for that block, so every ask after it is machinery's alone.
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(page.el("read-steer-count").text(), "1 of 3", "the premise: the cloud document didn't start");
  await page.el("read-next").click();
  await page.settle();
  await page.el("read-next").click();
  await page.settle();
  const gesture = page.audioStreams.at(-1);
  assert.equal(blockOf(gesture.url), "2", "the premise: the jumps didn't ask for the last block");
  assert.equal(reasonOf(gesture.url), "jump", "the premise: the last block wasn't reached by a gesture");
  assert.equal(page.prepareCalls.length, 1, "the premise: a jump prepared again instead of keeping its ticket");
  await giveAudio();
  assertStanding("the document playing its last block");
  assert.match(docLit(), /Closing block/, "the premise: the closing block isn't lit");
  assert.equal(page.el("doc-nav").hidden, false, "the premise: the navigator doesn't stand");
  const ticket = ticketOf(gesture.url);

  // Hold the read and fail its stream under the pause. The failure doesn't end a read the
  // reader only paused (`#434`); it leaves the read standing and stale, which is the state
  // whose Resume jumps rather than carrying the dead stream on.
  const holdAndFail = async (why) => {
    await page.el("read-aloud").click();
    await page.settle();
    assert.equal(page.el("read-aloud-label").text(), "Resume", `${why}: the premise, the read isn't held`);
    assertStanding(`${why}, held`);
    page.audioStreams.at(-1).controller.fail();
    await page.settle();
    assert.equal(page.el("read-aloud-label").text(), "Resume",
      `${why}: the premise, the stream failing under the pause ended the held read`);
    assertStanding(`${why}, its stream failed under the pause`);
  };

  // Machinery spends exactly the allowance the page states. Each Resume asks the same live
  // ticket for the same last block as a "resume" and prepares nothing, so the ledger is
  // counting one ticket-and-block throughout rather than starting over on a fresh one.
  const limit = sourceConstant("READ_REASK_LIMIT");
  for (let ask = 1; ask <= limit; ask += 1) {
    await holdAndFail(`machinery ask ${ask}`);
    const streams = page.audioStreams.length;
    await page.el("read-aloud").click();
    await page.settle();
    assert.equal(page.audioStreams.length, streams + 1, `machinery ask ${ask} didn't ask for the held block again`);
    const resumed = page.audioStreams.at(-1);
    assert.equal(ticketOf(resumed.url), ticket, `machinery ask ${ask} left the live retained ticket`);
    assert.equal(blockOf(resumed.url), "2", `machinery ask ${ask} didn't resume the last block`);
    assert.equal(reasonOf(resumed.url), "resume", `machinery ask ${ask} doesn't name itself machinery`);
    assert.equal(page.prepareCalls.length, 1, `machinery ask ${ask} prepared a fresh ticket nobody had counted`);
    await giveAudio();
    assert.equal(page.el("read-aloud-label").text(), "Pause", `machinery ask ${ask} didn't carry the read on`);
    assertStanding(`machinery ask ${ask} playing`);
  }

  // One ask past the allowance, reached the same synchronous way. The cap refuses it before
  // a player or a request exists, says why, and ends the read for real.
  await holdAndFail("the ask past the cap");
  const streams = page.audioStreams.length;
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(page.audioStreams.length, streams, "the ask past the cap still went to the voice");
  assert.equal(page.prepareCalls.length, 1, "the cap prepared again on its way out");
  assert.equal(page.el("status").textContent, "That read was asked for too many times; tap it to hear it again.",
    "the premise: the re-ask cap didn't refuse this resume, so nothing here tests its teardown");
  assert.equal(page.el("status-line").hidden, false, "the cap's reason doesn't stand on the status line");
  assert.equal(playingId(page), null, "the cap left something playing");
  assert.equal(ownerPending(page), null, "the cap left the document pending");
  assert.equal(ownerReadState(page), "ready", "the cap didn't leave the owner ready");
  // What the failed-jump leg above holds a died read to, and what a stop under the jump flag
  // stranded: no strip, no count the owner will still speak from, no timeline of the painted
  // position, no light or navigator, and Auto back in the slot the bookmark held.
  assert.equal(page.el("read-steer").hidden, true, "the strip outlived the read the cap ended");
  assert.equal(readStrip(page), null, "the playback layout outlived the read the cap ended");
  assert.equal(page.pure("readAloudOwner().readingLabel()"), "reading",
    "the painted count still stands for a read that was asked for too many times");
  assert.equal(page.el("read-timeline").children.length, 0, "the painted timeline outlived the read the cap ended");
  assert.equal(docLit(), "", "the cap left the closing block lit for a read that ended");
  assert.equal(page.el("doc-nav").hidden, true, "the cap left the navigator standing");
  assert.equal(page.el("read-autoplay").hidden, false, "Auto isn't back in the slot after the cap");
  assert.equal(page.el("read-bookmark").hidden, true, "the document bookmark kept the slot after the cap");
  assert.equal(page.el("read-aloud-label").text(), "Read", "the bar still offers a transport for the ended read");
  assert.equal(page.el("read-aloud-stop").hidden, true, "the bar's Stop outlived the read the cap ended");
  assert.deepEqual(page.dismissCalls, [], "the capped document archived something");
});

test("`#3400 document-bookmarks`: a Discuss summary read through the same owner keeps Auto, on a page whose document read already took the slot", async () => {
  // The reader isn't `readDocument`'s only caller: the Discuss panel reads its summary through the
  // shared owner too (`#1501 discuss-read-aloud-parity`), and a summary has no document to
  // bookmark. A slot keyed off any standing payload therefore loses Auto there and gains a button
  // whose handler belongs to the documents reader, which can only say there's nothing to
  // bookmark. The payload says which surface owns it instead, and only the reader sets that flag.
  // The device voice carries this leg because the slot is rendered where the payload is made,
  // ahead of the playback branch, and again at every transport render; the walk above already
  // holds the cloud windows a summary can't add to.
  const page = devicePage();
  page.discussAvailable = true;
  const summaryBlocks = [
    "The runner was restarted by hand overnight.",
    "The budget landed, and the rewrite is still a draft.",
    "Nothing else needs the reader today.",
  ];
  const createdMs = Date.UTC(2026, 7, 19, 14, 4, 0);
  page.discussSummary = {
    text: summaryBlocks.join("\n\n"),
    textHtml: summaryBlocks.map((block) => `<p>${block}</p>`).join(""),
    createdMs,
  };
  const assertSummarySlot = (why) => {
    assert.equal(page.el("read-autoplay").hidden, false, `${why}: Auto is not in the strip's left slot`);
    assert.equal(page.el("read-bookmark").hidden, true, `${why}: the document bookmark stands in the strip`);
  };

  // The document first, through the real reader, so this page is one where the slot really has
  // swapped and the bookmark really has stood in it.
  await openWiredDocument(page);
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(playingId(page), "doc:field-notes", "the premise: no document is being read");
  assert.equal(page.el("read-steer").hidden, false, "the premise: the document read draws no strip");
  assert.equal(page.el("read-bookmark").hidden, false,
    "the premise: the document read never took the slot, so a summary keeping Auto proves nothing");
  assert.equal(page.el("read-autoplay").hidden, true, "the premise: Auto stands in a document read's strip");
  await page.el("read-aloud-stop").click();
  await page.settle();
  assert.equal(playingId(page), null, "Stop left the document playing");
  assertSummarySlot("the strip after the document stopped");

  // The channel, its real Discuss panel, and the saved summary the server holds for it.
  await showDiscord(page, [
    message({ id: "1000000000000000001", content: "the runner hung overnight",
      timestamp: "2026-08-19T14:00:00Z" }),
    message({ id: "1000000000000000002", author_id: "1000000000000000012",
      content: "the budget landed", timestamp: "2026-08-19T14:01:00Z" }),
  ]);
  await page.el("discuss-open").click();
  await page.settle();
  assert.equal(page.el("discuss-panel").hidden, false, "fixture: Discuss did not open");
  assert.deepEqual(page.el("discuss-answer").children.map((block) => block.text()), summaryBlocks,
    "the premise: the saved summary isn't drawn in the panel");
  assert.equal(page.el("read-steer").hidden, true,
    "the premise: a strip stands before the summary read, and the panel's Read yields to one");

  // The bar's Read is the summary's while Discuss stands open (`#1531`).
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(playingId(page), `doc:discuss:${CHANNEL.id}||${createdMs}`,
    "the premise: the panel's summary isn't the read standing, under its record key");
  assert.equal(playingKind(page), "document", "the premise: the owner didn't take it as a document payload");
  assert.equal(page.el("read-steer").hidden, false, "the summary read draws no strip");
  assert.equal(page.el("read-steer-count").text(), "1 of 3", "the strip doesn't count the summary's blocks");
  assert.equal(page.deviceSpeech.utterances.at(-1).text, summaryBlocks[0],
    "the voice isn't saying the summary's first block");
  assert.equal(litBlock(page.el("discuss-answer")), `p:${summaryBlocks[0]}`,
    "the summary read lit no block of its own");
  assert.equal(page.el("doc-nav").hidden, true, "the documents navigator followed into the summary read");
  assertSummarySlot("a Discuss summary read playing");

  // An arrow jump rebuilds the payload from the retained one, which whitelists its fields. That
  // rebuild has to neither invent a reader for a summary nor drop the read it carries.
  await page.el("read-next").click();
  await page.settle();
  assert.equal(playingId(page), `doc:discuss:${CHANNEL.id}||${createdMs}`, "the jump lost the summary read");
  assert.equal(page.el("read-steer").hidden, false, "the strip went for the summary's jump");
  assert.equal(page.el("read-steer-count").text(), "2 of 3", "Next didn't move the summary");
  assert.equal(page.deviceSpeech.utterances.at(-1).text, summaryBlocks[1],
    "the jump didn't say the summary's second block");
  assert.equal(litBlock(page.el("discuss-answer")), `p:${summaryBlocks[1]}`,
    "the jumped summary lit no second block");
  assertSummarySlot("a Discuss summary read after its jump");

  // Closing the panel stops its own read by its key, and the slot is left as a message's.
  await page.el("discuss-close").click();
  await page.settle();
  assert.equal(playingId(page), null, "closing Discuss left its summary playing");
  assert.equal(page.el("read-steer").hidden, true, "the strip outlived the summary read");
  assert.equal(litBlock(page.el("discuss-answer")), "", "closing Discuss left a summary block lit");
  assertSummarySlot("the strip after the summary stopped");
  assert.deepEqual(page.dismissCalls, [], "the summary read archived something");
});

// --- `#2864 vibe-talk-react-keeps-reading` ------------------------------------------------------------
//
// The owner, 2026-11-22: "React button is dying for me without any explicit error message. It just does
// nothing and exits reading". In real Chromium (a phone at 360x780, Autoplay off) the strip went the moment a
// message read ended, the list grew into its room, and a React pressed a moment late landed on a row's Thread
// button there, which left reading with nothing opened. Every press now opens the reply on the words heard,
// or says why not in the error panel with the read left as it was.

const REACT_FIRST = "The first sentence of the message is here.";
const REACT_LAST = "And this is the very last sentence of it.";

/** What React's press left: the reply, the read and the mode, and what the error panel says. */
function reactLeft(page) {
  return {
    reply: page.el("quick-reply").hidden === false,
    playing: playingId(page),
    held: page.pure("readAloudOwner().nowPlaying ? readAloudOwner().nowPlaying.paused === true : null"),
    mode: page.pure("readAloudOwner().readingMode"),
    error: String(page.el("error").textContent || ""),
  };
}

/** A device-voice read of `messages[0]` in reading mode, Autoplay as `autoplay` says. */
async function reactReadPage(messages, autoplay = false) {
  const page = devicePage(undefined, new Map([["vibe-talk.voice.autoplay", autoplay ? "1" : "0"]]));
  await signIn(page);
  const rows = await inReadingMode(page, messages);
  await rows[0].dispatch("click", {});
  await page.settle();
  return { page, rows };
}

/** Say every utterance the device voice has started, to the read's end. */
async function hearToEnd(page, id) {
  for (let guard = 0; guard < 20 && playingId(page) === id; guard += 1) {
    page.deviceSpeech.utterances.at(-1).end();
    await page.settle();
  }
  assert.notEqual(playingId(page), id, "fixture: the read never ended");
}

test("`#2864 vibe-talk-react-keeps-reading`: after a read heard to its end the strip stays and React replies to its last words, then the strip goes", async () => {
  const id = "1000000000000000001";
  const { page } = await reactReadPage([
    message({ id, content: `${REACT_FIRST} ${REACT_LAST}`, timestamp: "2026-08-19T05:30:00.000Z" }),
    message({ id: "1000000000000000002", content: "A message after it.", timestamp: "2026-08-19T05:31:00.000Z" }),
  ]);
  const layout = page.document.documentElement.getAttribute("data-read-strip");
  await hearToEnd(page, id);
  assert.deepEqual(page.dismissCalls, [{ messages: [id] }], "the premise: the read did not end as heard");
  // Before: the strip went at once and the list grew into its room, so the thumb's press landed on a row.
  assert.equal(page.el("read-steer").hidden, false, "the strip went from under the thumb the moment the read ended");
  assert.equal(page.document.documentElement.getAttribute("data-read-strip"), layout,
    "the read's end changed the layout under the thumb at once");
  assert.equal(page.el("read-react").hidden, false, "React left with the read's end");
  assert.equal(page.el("read-react").disabled, false, "React cannot be pressed in its moment after the read");
  await page.el("read-react").click();
  await page.settle();
  const left = reactLeft(page);
  assert.equal(left.reply, true, `React in its moment after the read opened no reply: ${JSON.stringify(left)}`);
  assert.equal(page.el("quick-reply-quote").textContent, REACT_LAST, "React did not quote the message's last words");
  assert.equal(left.mode, true, "React left reading mode");
  assert.equal(left.playing, null, "React started another read");
  assert.equal(left.error, "", "React said it failed where it opened the reply");
  await page.el("quick-reply-text").setValue("about that last line");
  await page.el("quick-reply-send").click();
  await page.settle();
  const posted = page.repliesPosted.at(-1).body;
  assert.equal(posted.reply_to, id, "the reply is not to the message just heard");
  assert.equal(posted.text, `> ${REACT_LAST}\n\nabout that last line`);
  assert.equal(page.el("read-steer").hidden, true, "the strip stayed once its moment was spent");

  // Untouched, the moment passes and the strip goes, the layout given back as a read's end gives it.
  const again = await reactReadPage([message({ id, content: `${REACT_FIRST} ${REACT_LAST}` })]);
  await hearToEnd(again.page, id);
  assert.equal(again.page.el("read-steer").hidden, false, "the premise: the strip went at the read's end");
  assert.equal(again.page.expireTimers(sourceConstant("READ_END_REACT_MS")), 1, "no moment after the read was armed");
  await again.page.settle();
  assert.equal(again.page.el("read-steer").hidden, true, "the strip outlived React's moment after the read");
  assert.equal(again.page.el("read-react").hidden, true, "React outlived its moment after the read");
  assert.equal(again.page.document.documentElement.hasAttribute("data-read-strip"), false, "the layout was not given back");
  assert.equal(again.page.pure("readAloudOwner().readingMode"), true, "the moment's end left reading mode");
});

test("`#2864 vibe-talk-react-keeps-reading`: a tap on another row or Stop ends React's moment after the read", async () => {
  const id = "1000000000000000001";
  const { page, rows } = await reactReadPage([
    message({ id, content: `${REACT_FIRST} ${REACT_LAST}`, timestamp: "2026-08-19T05:30:00.000Z" }),
    message({ id: "1000000000000000002", content: "A message after it, read next.", timestamp: "2026-08-19T05:31:00.000Z" }),
  ]);
  await hearToEnd(page, id);
  assert.equal(page.el("read-react").hidden, false, "the premise: React left with the read's end");
  await rows[1].dispatch("click", {});
  await page.settle();
  assert.equal(playingId(page), "1000000000000000002", "the premise: the tap did not read its row");
  await page.el("read-react").click();
  await page.settle();
  assert.equal(page.el("quick-reply-quote").textContent, "A message after it, read next.",
    "after the reader started another read, React still answered the message before it");
  await page.el("quick-reply-cancel").click();
  await page.settle();

  const stopped = await reactReadPage([message({ id, content: `${REACT_FIRST} ${REACT_LAST}` })]);
  await hearToEnd(stopped.page, id);
  await stopped.page.el("read-aloud").click();
  await stopped.page.settle();
  assert.equal(stopped.page.pure("readAloudOwner().readingMode"), false, "the premise: Read did not leave reading mode");
  assert.equal(stopped.page.el("read-steer").hidden, true, "the strip outlived leaving reading mode");
  assert.equal(stopped.page.el("read-react").hidden, true, "React outlived leaving reading mode");
});

test("`#2864 vibe-talk-react-keeps-reading`: with Autoplay on, React in its moment answers the message just heard and holds the next read", async () => {
  const ids = ["1000000000000000001", "1000000000000000002"];
  const second = "The second message starts to be read here.";
  const { page } = await reactReadPage([
    message({ id: ids[0], content: `${REACT_FIRST} ${REACT_LAST}`, timestamp: "2026-08-19T05:30:00.000Z" }),
    message({ id: ids[1], content: second, timestamp: "2026-08-19T05:31:00.000Z" }),
  ], true);
  await hearToEnd(page, ids[0]);
  assert.equal(playingId(page), ids[1], "the premise: Autoplay did not go on to the next message");
  const said = page.deviceSpeech.utterances.length;
  await page.el("read-react").click();
  await page.settle();
  const left = reactLeft(page);
  assert.equal(left.reply, true, `React in its moment opened no reply: ${JSON.stringify(left)}`);
  // Before: React held the next read and quoted ITS first words, though the reader reacted to the last.
  assert.equal(page.el("quick-reply-quote").textContent, REACT_LAST, "React answered the next read, not the message heard");
  assert.equal(left.playing, ids[1], "React stopped the next read");
  assert.equal(left.held, true, "the next read plays on under the reply");
  await page.el("quick-reply-text").setValue("one more thing");
  await page.el("quick-reply-send").click();
  await page.settle();
  assert.equal(page.repliesPosted.at(-1).body.reply_to, ids[0], "the reply is not to the message just heard");
  assert.equal(page.el("read-aloud-label").text(), "Pause", "Send did not carry the next read on");
  assert.ok(page.deviceSpeech.utterances.length > said, "Send did not carry the next read on");
  assert.match(String(page.deviceSpeech.utterances.at(-1).text), /second message/, "the read carried on elsewhere");

  // Past the moment, React answers the read in progress, as before.
  const later = await reactReadPage([
    message({ id: ids[0], content: `${REACT_FIRST} ${REACT_LAST}`, timestamp: "2026-08-19T05:30:00.000Z" }),
    message({ id: ids[1], content: second, timestamp: "2026-08-19T05:31:00.000Z" }),
  ], true);
  await hearToEnd(later.page, ids[0]);
  later.page.expireTimers(sourceConstant("READ_END_REACT_MS"));
  await later.page.settle();
  await later.page.el("read-react").click();
  await later.page.settle();
  assert.equal(later.page.el("quick-reply-quote").textContent, second, "past its moment React did not answer the read in progress");
});

test("`#2864 vibe-talk-react-keeps-reading`: React on a read whose row is not on screen never holds the read for nothing", async () => {
  const id = "1000000000000000001";
  for (const how of ["hidden", "removed"]) {
    const { page, rows } = await reactReadPage([
      message({ id, content: `${REACT_FIRST} ${REACT_LAST}`, timestamp: "2026-08-19T05:30:00.000Z" }),
      message({ id: "1000000000000000002", content: "A message after it.", timestamp: "2026-08-19T05:31:00.000Z" }),
    ]);
    assert.equal(playingId(page), id, `${how}: the premise: the message is not being read`);
    // As a fold or a filter hides a row, or the list's window lets it go.
    if (how === "hidden") rows[0].hidden = true;
    else rows[0].parentNode.removeChild(rows[0]);
    const cancelled = page.deviceSpeech.cancellations;
    await page.el("read-react").click();
    await page.settle();
    await page.settle();
    const left = reactLeft(page);
    // Before: the read was held, React went grey and nothing was opened or said.
    assert.ok(left.reply || left.error !== "", `${how}: React did nothing and said nothing: ${JSON.stringify(left)}`);
    if (left.reply) {
      assert.equal(page.el("quick-reply-quote").textContent, REACT_FIRST, `${how}: the reply does not quote the words heard`);
      assert.equal(left.held, true, `${how}: the read plays on under the reply`);
    } else {
      assert.match(left.error, /React/, `${how}: the error panel does not say what failed`);
      assert.equal(left.held, false, `${how}: React held the read and opened nothing`);
      assert.equal(page.deviceSpeech.cancellations, cancelled, `${how}: React stopped the device voice and opened nothing`);
    }
    assert.equal(left.mode, true, `${how}: React left reading mode`);
    assert.equal(left.playing, id, `${how}: React ended the read`);
  }
});

test("`#2864 vibe-talk-react-keeps-reading`: React on a document no message mentions says why, the read playing on", async () => {
  const page = devicePage();
  await openWiredDocument(page);
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(playingId(page), "doc:field-notes", "the premise: the document is not playing");
  const cancelled = page.deviceSpeech.cancellations;
  await page.el("read-react").click();
  await page.settle();
  const left = reactLeft(page);
  // Before: the read was held and the reason went to the status line alone, which takes itself away.
  assert.equal(left.reply, false, "React opened a reply with nowhere to post it");
  assert.match(left.error, /no message has mentioned this document/, "the error panel does not say why React opened nothing");
  assert.equal(left.held, false, "React held the document read and opened nothing");
  assert.equal(page.deviceSpeech.cancellations, cancelled, "React stopped the device voice and opened nothing");
  assert.equal(page.el("read-aloud-label").text(), "Pause", "the document read does not play on");
  await page.el("read-aloud-stop").click();
  await page.settle();
});

test("#3416 reverse-autoplay-unread: a banner switch backwards skips archived messages, and K Back presses land K unread back", async () => {
  const page = newPage();
  page.enableStreamedAudio();
  page.enableAbort();
  const ids = [1,2,3,4,5,6].map((at) => `100000000000000000${at}`);
  for (const id of ids) page.speechBlocks[id] = BLOCKED_KINDS;
  await signIn(page);
  // Archived messages intervene everywhere the owner saw unarchive buttons.
  page.dealtWith.add(ids[1]); page.dealtWith.add(ids[3]);
  const rows = await inReadingMode(page, ids.map((id, at) => message({
    id, author_id: `100000000000000001${at}`,
    content: "The run finished.\n\n- the budget landed\n- the rewrite is a draft",
    content_html: BLOCKED_HTML, timestamp: `2026-08-19T05:3${at}:00.000Z`,
  })));
  await rows[4].dispatch("click", {}); await page.settle();
  await page.el("read-autoplay").click();
  await finishFromStrip(page);
  assert.deepEqual(streamedMessages(page), [ids[4], ids[5]]);
  await finishFromStrip(page);
  assert.equal(page.el("autoplay-turn").hidden, false, "no banner at the end");
  await page.el("autoplay-turn-go").click(); await page.settle();
  assert.deepEqual(streamedMessages(page), [ids[4], ids[5], ids[2]],
    "the banner switch read an archived message instead of the nearest unread");
  assert.equal(page.el("read-steer-count").text(), "1 of 3");
  // One Back at the top: one unread further back, archived skipped, nothing marked.
  const dismissed = page.dismissCalls.length;
  await page.el("read-prev").click(); await page.settle();
  assert.equal(streamedMessages(page).at(-1), ids[0]);
  assert.equal(page.el("read-steer-count").text(), "1 of 3");
  assert.equal(page.dismissCalls.length, dismissed, "Back marked a message read");
  // Right goes chunk by chunk and marks read only past the end.
  await page.el("read-next").click(); await page.settle();
  assert.equal(page.el("read-steer-count").text(), "2 of 3");
  assert.equal(page.dismissCalls.length, dismissed);
  await page.el("read-next").click(); await page.settle();
  await page.el("read-next").click(); await page.settle();
  assert.equal(page.dismissCalls.at(-1).messages[0], ids[0], "Right past the end didn't mark it read");
});

test("#3416 reverse-autoplay-unread: K Back presses in reverse land K unread messages back, each at its top", async () => {
  const { page, rows, ids } = await trailRead("reverse");
  await rows[2].dispatch("click", {}); await page.settle();
  await page.el("read-prev").click(); await page.settle();
  assert.equal(streamedMessages(page).at(-1), ids[1]);
  assert.equal(page.el("read-steer-count").text(), "1 of 3");
  await page.el("read-prev").click(); await page.settle();
  assert.equal(streamedMessages(page).at(-1), ids[0]);
  assert.equal(page.el("read-steer-count").text(), "1 of 3");
  assert.deepEqual(page.dismissCalls, [], "Back marked something read");
  // Nothing unread above: Back stays, rather than falling through to an archived trail.
  await page.el("read-prev").click(); await page.settle();
  assert.equal(streamedMessages(page).at(-1), ids[0]);
});

/** #3416: an archived root whose thread goes read, first unread, unread again, beside another thread and a plain row. */
async function archivedThreadPage(mode, view, dealt = [], options = {}) {
  const store = new Map([["vibe-talk.voice.autoplay", mode]]);
  const page = options.cloud ? newPage(store) : devicePage(undefined, store);
  if (options.cloud) { page.enableStreamedAudio(); page.enableAbort(); }
  if (options.wide) page.wideDesk = true;
  if (options.ownerRoot || options.ownerReplies) page.ownerAuthorIds = ["U0OWNER"];
  if (options.ownerRoot) page.ownDecided.add("201");
  if (options.ownerReplies) for (const id of ["208", "209"]) page.ownDecided.add(id);
  const first = { id: "spaces/A/threads/one", root_message_id: "201", is_root: true,
    reply_count: 3, reply_count_exact: true,
    ...(options.unheld ? { unread_count: 2, unread_exact: true } : {}) };
  const second = { id: "spaces/A/threads/two", root_message_id: "203", is_root: true,
    reply_count: 1, reply_count_exact: true };
  const messages = [
    message({ id: "200", author_id: "1000000000000000010", content: "Old plain message." }),
    message({ id: "201", ...(options.ownerRoot
      ? { author: "owner", author_id: "U0OWNER", author_is_bot: false }
      : { author_id: "1000000000000000011" }), content: "Archived thread root.", thread: first }),
    message({ id: "202", author_id: "1000000000000000012", content: "Archived reply.", thread: { ...first, is_root: false } }),
    message({ id: "208", ...(options.ownerReplies
      ? { author: "owner", author_id: "U0OWNER", author_is_bot: false }
      : { author_id: "1000000000000000013" }), content: "First unread reply.", thread: { ...first, is_root: false } }),
    message({ id: "209", ...(options.ownerReplies
      ? { author: "owner", author_id: "U0OWNER", author_is_bot: false }
      : { author_id: "1000000000000000014" }), content: "Later unread reply.", thread: { ...first, is_root: false } }),
    message({ id: "203", author_id: "1000000000000000015", content: "Second thread root.", thread: second }),
    message({ id: "204", author_id: "1000000000000000016", content: "Second thread reply.", thread: { ...second, is_root: false } }),
    message({ id: "205", author_id: "1000000000000000017", content: "Later plain unread." }),
  ];
  page.threadingSupported = true;
  page.threads = [first, second].map((thread) => ({
    id: thread.id, root: messages.find((m) => m.id === thread.root_message_id),
    title: thread.root_message_id === "201" ? "First discussion" : "Second discussion",
    reply_count: thread.reply_count, reply_count_exact: true,
    updated_at: messages.filter((m) => m.thread && m.thread.id === thread.id).at(-1).timestamp,
  }));
  page.messages = messages;
  if (options.unheld) {
    // No view but the thread's own read brings its replies, as a paged All leaves them.
    const serve = page.timeline;
    page.timeline = async (path, opts) => {
      if (new URL(path, "http://fixture.test").searchParams.get("view") === "thread") return serve(path, opts);
      const all = page.messages;
      page.messages = all.filter((m) => !m.thread || m.thread.is_root || m.thread.id !== first.id);
      try { return await serve(path, opts); } finally { page.messages = all; }
    };
  }
  for (const id of [...(options.oldUnread ? [] : ["200"]), ...(options.rootUnread ? [] : ["201"]), "202", ...dealt]) page.dealtWith.add(id);
  await signIn(page);
  await showDiscord(page, messages);
  await pickThread(page, view);
  await chooseReadMode(page, options.readMode || "Show read");
  page.pure("setReadingMode(true)");
  await page.settle();
  return page;
}

const deviceWords = (page) => page.deviceSpeech.utterances.map((utterance) => utterance.text);

test("#3416 reverse-autoplay-unread: Main's archived root opens its thread at the first unread reply, by Back and by the banner", async () => {
  // Back: the visible root carries unread replies, so Back can't stay put or read the archived root.
  const page = await archivedThreadPage("reverse", "main", ["203", "204"]);
  assert.equal(rowWithId(page, "201").getAttribute("data-unread-replies"), "2", "the premise lost the unread replies");
  await rowWithId(page, "205").dispatch("click", {}); await page.settle();
  await page.el("read-prev").click(); await page.settle();
  assert.deepEqual(deviceWords(page), ["Later plain unread.", "First unread reply."],
    "reverse Back didn't open the thread at its first unread reply");
  assert.equal(rowWithId(page, "208").getAttribute("data-reading"), "true", "the reply being read isn't the row lit");
  assert.deepEqual(page.dismissCalls, [], "Back marked something read on its way into the thread");
  // The thread is heard as one unit in its own order, whichever way the sweep outside
  // it runs, and only then does the sweep come back to Main: nothing older stands there,
  // while the plain row Back left unread is the one thing below the root.
  page.deviceSpeech.utterances.at(-1).end(); await page.settle();
  assert.equal(deviceWords(page).at(-1), "Later unread reply.",
    "a reverse sweep called the thread finished with its later reply still standing");
  assert.equal(page.el("autoplay-turn").hidden, true, "the thread's own replies raised a banner");
  page.deviceSpeech.utterances.at(-1).end(); await page.settle();
  assert.equal(page.el("autoplay-turn").hidden, false, "the plain row below the root raised no banner");
  assert.equal(page.el("autoplay-turn-words").text(), "Nothing unread above · 1 unread below");
  await page.el("autoplay-turn-go").click(); await page.settle();
  assert.equal(deviceWords(page).at(-1), "Later plain unread.", "the turn didn't read on in Main");

  // The banner: a forward sweep that runs out counts the archived root's thread, and its
  // one click opens that thread rather than claiming nothing is unread.
  const banner = await archivedThreadPage("1", "main", ["203", "204"]);
  await rowWithId(banner, "205").dispatch("click", {}); await banner.settle();
  banner.deviceSpeech.utterances.at(-1).end(); await banner.settle();
  assert.equal(banner.el("autoplay-turn").hidden, false, "the unread thread above raised no banner");
  assert.equal(banner.el("autoplay-turn-words").text(), "Nothing unread below · 1 unread above");
  assert.notEqual(banner.el("status").text(), "Autoplay: nothing unread below.");
  await banner.el("autoplay-turn-go").click(); await banner.settle();
  assert.deepEqual(deviceWords(banner), ["Later plain unread.", "First unread reply."],
    "the banner switch didn't open the thread at its first unread reply");
});

test("#3416 reverse-autoplay-unread: an archived card root opens its thread, and a paused Back into it stays paused", async () => {
  const startSecondCard = async (page) => {
    const cards = [...page.el("side-cards").children].filter((row) => row.hasAttribute("data-card"));
    assert.equal(cards.length, 2, "the premise lost its cards");
    assert.equal(cards[0].hasAttribute("data-thread-read"), false, "the archived card's thread isn't unread");
    await cards[1].descendants().find((node) => node.hasClass("side-card")).click();
    await page.settle();
    assert.deepEqual(deviceWords(page), ["Second thread root."]);
  };
  // A natural reverse advance: the card isn't read as its archived root and isn't skipped.
  const page = await archivedThreadPage("reverse", "threads", ["204"]);
  await startSecondCard(page);
  page.deviceSpeech.utterances.at(-1).end(); await page.settle();
  assert.deepEqual(deviceWords(page), ["Second thread root.", "First unread reply."],
    "the advance didn't open the archived card's thread at its first unread reply");
  assert.equal(rowWithId(page, "208").getAttribute("data-reading"), "true");

  // Back while held carries the hold through the card path: nothing speaks until Resume.
  const held = await archivedThreadPage("reverse", "threads", ["204"]);
  await startSecondCard(held);
  await held.el("read-aloud").click(); await held.settle();
  assert.equal(held.el("read-aloud-label").text(), "Resume");
  await held.el("read-prev").click(); await held.settle();
  assert.deepEqual(deviceWords(held), ["Second thread root."], "a paused card Back started the device voice");
  assert.equal(held.el("read-aloud-label").text(), "Resume", "a paused card Back lost the pause");
  assert.equal(rowWithId(held, "208").getAttribute("data-reading"), "true", "the held reply isn't the row standing read");
  await held.el("read-aloud").click(); await held.settle();
  assert.equal(deviceWords(held).at(-1), "First unread reply.", "Resume didn't speak the cued reply");
});

test("#3416 reverse-autoplay-unread: a paused reverse Back cues the previous unread held on both voices", async () => {
  const { page, rows, ids } = await trailRead("reverse");
  await rows[2].dispatch("click", {}); await page.settle();
  await page.el("read-aloud").click(); await page.settle();
  assert.equal(page.audio.state, "suspended");
  assert.equal(page.el("read-aloud-label").text(), "Resume");
  await page.el("read-prev").click(); await page.settle();
  assert.equal(streamedMessages(page).at(-1), ids[1], "cloud Back didn't cue the previous unread");
  assert.equal(page.el("read-steer-count").text(), "1 of 3");
  assert.equal(page.audio.state, "suspended", "Back started cloud audio nobody pressed Play for");
  assert.equal(page.el("read-aloud-label").text(), "Resume");
  await page.el("read-aloud").click(); await page.settle();
  assert.equal(page.audio.state, "running", "Resume didn't start the cued cloud read");
  assert.equal(page.el("read-aloud-label").text(), "Pause");

  const device = devicePage(undefined, new Map([["vibe-talk.voice.autoplay", "reverse"]]));
  await signIn(device);
  const texts = ["Alpha opens. Alpha goes on.", "Bravo opens. Bravo goes on.", "Charlie opens. Charlie goes on."];
  const deviceRows = await inReadingMode(device, texts.map((content, at) => message({
    id: `100000000000000000${at + 1}`, author_id: `100000000000000001${at}`, content,
    timestamp: `2026-08-19T05:3${at}:00.000Z`,
  })));
  await deviceRows[2].dispatch("click", {}); await device.settle();
  await device.el("read-aloud").click(); await device.settle();
  const spoken = device.deviceSpeech.utterances.length;
  await device.el("read-prev").click(); await device.settle();
  assert.equal(device.deviceSpeech.utterances.length, spoken, "Back spoke the previous message while paused");
  assert.equal(device.el("read-aloud-label").text(), "Resume");
  await device.el("read-aloud").click(); await device.settle();
  assert.match(deviceWords(device).at(-1), /Bravo opens/, "Resume didn't speak the cued device read");
});

test("#3416 reverse-autoplay-unread: a mixed grouped row keeps its landing and lights its unread part", async () => {
  const page = newPage(new Map([["vibe-talk.voice.autoplay", "reverse"]]));
  page.enableStreamedAudio(); page.enableAbort();
  const archived = "1000000000000000001";
  const unread = "1000000000000000002";
  const later = "1000000000000000003";
  for (const id of [archived, unread, later]) page.speechBlocks[id] = BLOCKED_KINDS;
  page.dealtWith.add(archived);
  const fillers = (from, hour) => Array.from({ length: 8 }, (_, at) => {
    const id = `10000000000000001${String(from + at).padStart(2, "0")}`;
    page.dealtWith.add(id);
    return message({ id, author_id: `10000000000000002${String(from + at).padStart(2, "0")}`,
      content: `Archived filler ${from + at}, with enough words to stand as a row of its own in the list.`,
      timestamp: `2026-08-19T0${hour}:${String(at * 5).padStart(2, "0")}:00.000Z` });
  });
  await signIn(page);
  await inReadingMode(page, [
    ...fillers(0, 1),
    message({ id: archived, author_id: "1000000000000000010", content: "Archived opening.",
      content_html: "<p>Archived opening.</p>\n<ul>\n<li>archived middle</li>\n<li>archived end</li>\n</ul>\n",
      timestamp: "2026-08-19T05:30:00.000Z" }),
    message({ id: unread, author_id: "1000000000000000010", content: "Unread opening.",
      content_html: "<p>Unread opening.</p>\n<ul>\n<li>unread middle</li>\n<li>unread end</li>\n</ul>\n",
      timestamp: "2026-08-19T05:30:01.000Z" }),
    ...fillers(20, 6),
    message({ id: later, author_id: "1000000000000000011", content: "Later.",
      content_html: BLOCKED_HTML, timestamp: "2026-08-19T07:40:00.000Z" }),
  ]);
  await chooseReadMode(page, "Show read");
  const grouped = rowWithId(page, unread);
  assert.equal(grouped.getAttribute("data-ids"), `${archived} ${unread}`, "the premise isn't one mixed grouped row");
  await rowWithId(page, later).dispatch("click", {}); await page.settle();
  const area = page.el("scroll-area");
  area.scrollTop = area.scrollHeight;
  const before = area.scrollTop;
  assert.ok(before > 0, "the fixture cannot scroll, so the landing proves nothing");
  await page.el("read-prev").click(); await page.settle();
  assert.equal(streamedMessages(page).at(-1), unread, "Back read the archived first half");
  const landed = rowWithId(page, unread);
  assert.equal(landed.getAttribute("data-reading"), "true", "the grouped row being read isn't marked reading");
  assert.equal(litBlock(landed), "p:Unread opening.", "the light didn't start at the unread part");
  assert.ok(area.scrollTop < before, "the advance landing didn't move the list to the grouped row");
  // The landing is on the unread part, not the row's archived head above it.
  const lit = everyElement(landed).find((node) => node.getAttribute && node.getAttribute("data-reading-block") === "current");
  assert.ok(lit.getBoundingClientRect().top >= area.getBoundingClientRect().top &&
    lit.getBoundingClientRect().top < area.getBoundingClientRect().top + area.clientHeight,
    `the unread part landed off screen at ${lit.getBoundingClientRect().top}`);
  // The identity holds through a jump's paint too, and a tap on the unread part jumps inside it.
  await page.el("read-next").click(); await page.settle();
  assert.equal(litBlock(rowWithId(page, unread)), "li:unread middle", "Next lost the unread part's light");
  const groupedNow = rowWithId(page, unread);
  const end = everyElement(groupedNow).find((node) => node.text && node.text().trim() === "unread end");
  await groupedNow.dispatch("click", { target: end }); await page.settle();
  assert.equal(page.el("read-steer-count").text(), "3 of 3", "a tap on the unread part didn't jump inside the read");
  assert.equal(litBlock(rowWithId(page, unread)), "li:unread end");
  // And a tap on the block being read stops it, rather than starting the archived half.
  const groupedAgain = rowWithId(page, unread);
  await groupedAgain.dispatch("click", {
    target: everyElement(groupedAgain).find((node) => node.text && node.text().trim() === "unread end"),
  });
  await page.settle();
  assert.equal(page.el("read-steer").hidden, true, "a tap on the grouped block being read didn't stop it");

  // A natural forward advance into the same shape lights it too, not only Back.
  const forward = newPage(new Map([["vibe-talk.voice.autoplay", "1"]]));
  forward.enableStreamedAudio(); forward.enableAbort();
  for (const id of [archived, unread, later]) forward.speechBlocks[id] = BLOCKED_KINDS;
  forward.dealtWith.add(archived);
  await signIn(forward);
  const forwardRows = await inReadingMode(forward, [
    message({ id: later, author_id: "1000000000000000011", content: "First.",
      content_html: BLOCKED_HTML, timestamp: "2026-08-19T05:20:00.000Z" }),
    message({ id: archived, author_id: "1000000000000000010", content: "Archived opening.",
      content_html: "<p>Archived opening.</p>\n<ul>\n<li>archived middle</li>\n<li>archived end</li>\n</ul>\n",
      timestamp: "2026-08-19T05:30:00.000Z" }),
    message({ id: unread, author_id: "1000000000000000010", content: "Unread opening.",
      content_html: "<p>Unread opening.</p>\n<ul>\n<li>unread middle</li>\n<li>unread end</li>\n</ul>\n",
      timestamp: "2026-08-19T05:30:01.000Z" }),
  ]);
  await forwardRows[0].dispatch("click", {}); await forward.settle();
  await finishFromStrip(forward);
  assert.equal(streamedMessages(forward).at(-1), unread);
  assert.equal(rowWithId(forward, unread).getAttribute("data-reading"), "true",
    "a forward advance left the grouped row dark");
  assert.equal(litBlock(rowWithId(forward, unread)), "p:Unread opening.");
});

test("#3416 reverse-autoplay-unread: Back marks the owner's own unread it skips, and isn't dead when no pane holds the read", async () => {
  const page = newPage(new Map([["vibe-talk.voice.autoplay", "reverse"]]));
  page.ownerAuthorIds = ["U0OWNER"];
  const ids = [1, 2, 3].map((n) => `100000000000000003${n}`);
  page.ownDecided.add(ids[1]);
  await signIn(page);
  const rows = await inReadingMode(page, ids.map((id, at) => message({ id,
    ...(at === 1 ? { author: "owner", author_id: "U0OWNER", author_is_bot: false }
      : { author_id: `100000000000000004${at}` }),
    content: `message ${at + 1}`, timestamp: `2026-08-19T05:3${at}:00.000Z` })));
  await rows[2].dispatch("click", {}); await page.settle();
  await page.el("read-prev").click(); await page.settle();
  assert.deepEqual(readAloudMessages(page), [ids[2], ids[0]], "Back read the owner's own message");
  assert.ok(page.dismissCalls.some((call) => call.messages.includes(ids[1])),
    "Back skipped the owner's own unread without marking it read");
  assert.ok(!page.dismissCalls.some((call) => call.messages.includes(ids[2])),
    "Back marked the message it left read");

  // A search-hidden current row is in no pane: Back falls back to what was heard
  // before rather than doing nothing at all.
  const hidden = await trailRead("reverse");
  await hidden.rows[2].dispatch("click", {}); await hidden.page.settle();
  await finishFromStrip(hidden.page);
  assert.deepEqual(streamedMessages(hidden.page), [hidden.ids[2], hidden.ids[1]]);
  const current = rowWithId(hidden.page, hidden.ids[1]);
  current.className = `${current.className} search-hidden`;
  await hidden.page.el("read-prev").click(); await hidden.page.settle();
  assert.equal(streamedMessages(hidden.page).at(-1), hidden.ids[2],
    "Back was dead when no pane held the current read");
  assert.equal(hidden.page.el("read-steer-count").text(), "3 of 3",
    "the fallback didn't rejoin what was heard before at its last chunk");
});

test("#3416 reverse-autoplay-unread: a natural finish opens the thread too, whoever wrote the root and wherever its replies stand", async () => {
  // The review's own shape: finishing the plain row in reverse, not Back.
  const natural = await archivedThreadPage("reverse", "main", ["203", "204"]);
  await rowWithId(natural, "205").dispatch("click", {}); await natural.settle();
  natural.deviceSpeech.utterances.at(-1).end(); await natural.settle();
  assert.deepEqual(deviceWords(natural), ["Later plain unread.", "First unread reply."]);
  assert.notEqual(natural.el("status").text(), "Autoplay: nothing unread above.");

  // A root heard out itself: its thread is the work its own row still holds, so the
  // sweep opens it next rather than passing the replies by.
  const root = await archivedThreadPage("1", "main", ["203", "204", "205"], { rootUnread: true });
  await rowWithId(root, "201").dispatch("click", {}); await root.settle();
  root.deviceSpeech.utterances.at(-1).end(); await root.settle();
  assert.deepEqual(deviceWords(root), ["Archived thread root.", "First unread reply."],
    "finishing a root passed its unread replies by");

  // The common owner root `#3327` already skipped: his words go read, the answer is read.
  const own = await archivedThreadPage("reverse", "main", ["203", "204"], { rootUnread: true, ownerRoot: true });
  await rowWithId(own, "205").dispatch("click", {}); await own.settle();
  own.deviceSpeech.utterances.at(-1).end(); await own.settle();
  assert.deepEqual(deviceWords(own), ["Later plain unread.", "First unread reply."],
    "the owner's own root kept its answer out of the sweep");

  // Replies no view has brought yet: the root's count keeps the thread in the sweep,
  // and opening it fetches the reply the voice then reads.
  const unheld = await archivedThreadPage("reverse", "main", ["203", "204"], { unheld: true });
  assert.ok(rowWithId(unheld, "201").hasAttribute("data-unread-replies"), "the premise lost its unread chip");
  await rowWithId(unheld, "205").dispatch("click", {}); await unheld.settle();
  unheld.deviceSpeech.utterances.at(-1).end(); await unheld.settle();
  assert.deepEqual(deviceWords(unheld), ["Later plain unread.", "First unread reply."],
    "an unheld reply was claimed as nothing unread");

  // Two columns: the thread opens on the right, and its reply is what's lit there.
  const desk = await archivedThreadPage("reverse", "columns", ["203", "204"], { wide: true });
  await rowWithId(desk, "205").dispatch("click", {}); await desk.settle();
  desk.deviceSpeech.utterances.at(-1).end(); await desk.settle();
  assert.deepEqual(deviceWords(desk), ["Later plain unread.", "First unread reply."],
    "two columns didn't open the thread the sweep reached");
  const side = [...desk.el("side-log").children]
    .find((row) => (row.getAttribute("data-ids") || "").split(" ").includes("208"));
  assert.ok(side, "the thread didn't open in the right column");
  assert.equal(side.getAttribute("data-reading"), "true");

  // A card in the list whose replies nothing has brought: the layout change answers
  // with the opening, so the read waits for the thread's own read to draw it.
  const list = await archivedThreadPage("reverse", "threads", ["204"], { unheld: true });
  const cards = [...list.el("side-cards").children].filter((row) => row.hasAttribute("data-card"));
  await cards[1].descendants().find((node) => node.hasClass("side-card")).click();
  await list.settle();
  list.deviceSpeech.utterances.at(-1).end(); await list.settle();
  assert.deepEqual(deviceWords(list), ["Second thread root.", "First unread reply."],
    "the list's opening wasn't waited for, so its unheld reply went unread");

  // The cloud voice, held: Back into the thread cues its reply without starting audio.
  const cloud = await archivedThreadPage("reverse", "main", ["203", "204"], { cloud: true });
  await rowWithId(cloud, "205").dispatch("click", {}); await cloud.settle();
  await cloud.el("read-aloud").click(); await cloud.settle();
  assert.equal(cloud.audio.state, "suspended");
  await cloud.el("read-prev").click(); await cloud.settle();
  assert.equal(rowWithId(cloud, "208").getAttribute("data-reading"), "true",
    "a held cloud Back didn't land on the thread's first unread reply");
  assert.equal(cloud.audio.state, "suspended", "Back into a thread started cloud audio while paused");
  assert.equal(cloud.el("read-aloud-label").text(), "Resume");
  await cloud.el("read-aloud").click(); await cloud.settle();
  assert.equal(cloud.audio.state, "running");

  // A thread whose only unread replies are the owner's own isn't opened at all:
  // they go read (`#3327`), and then nothing really is unread above.
  const ownOnly = await archivedThreadPage("reverse", "main", ["203", "204"], { ownerReplies: true });
  await rowWithId(ownOnly, "205").dispatch("click", {}); await ownOnly.settle();
  ownOnly.deviceSpeech.utterances.at(-1).end(); await ownOnly.settle();
  assert.deepEqual(deviceWords(ownOnly), ["Later plain unread."]);
  assert.ok(rowWithId(ownOnly, "205"), "the sweep opened a thread holding only the owner's own words");
  assert.ok(ownOnly.dismissCalls.some((call) => call.messages.includes("208") && call.messages.includes("209")),
    "the owner's own unread replies weren't marked read");

  // Under Fold read, the everyday shape: the archived root stands for its chip, and
  // the thread it opens unfolds at the reply the voice reads.
  const folded = await archivedThreadPage("reverse", "main", ["203", "204"], { readMode: "Fold read" });
  await rowWithId(folded, "205").dispatch("click", {}); await folded.settle();
  folded.deviceSpeech.utterances.at(-1).end(); await folded.settle();
  assert.deepEqual(deviceWords(folded), ["Later plain unread.", "First unread reply."],
    "Fold read lost the archived root's thread");
  assert.equal(rowWithId(folded, "208").getAttribute("data-reading"), "true");
});

/** #3416: hear the device read standing now to its end, and let the sweep settle. */
async function hearThreadReadOut(page) {
  page.deviceSpeech.utterances.at(-1).end();
  await page.settle();
}

test("#3416 reverse-autoplay-unread: the sweep comes back out of a thread it opened and finishes the list, both ways", async () => {
  // Forward over two archived roots and a plain row: the ordinary shape, since a
  // second thread below the first is what a channel usually looks like. Entering
  // the first thread used to end the sweep inside it, with the second thread's
  // reply and the plain message still unread under a status line saying nothing was.
  const forward = await archivedThreadPage("1", "main", ["203"], { oldUnread: true });
  await rowWithId(forward, "200").dispatch("click", {}); await forward.settle();
  for (let reads = 0; reads < 5; reads += 1) await hearThreadReadOut(forward);
  assert.deepEqual(deviceWords(forward), ["Old plain message.", "First unread reply.", "Later unread reply.",
    "Second thread reply.", "Later plain unread."],
  "a forward sweep didn't come back out of the threads it opened");
  assert.equal(forward.el("status").text(), "Autoplay: nothing unread below.");
  assert.equal(forward.el("autoplay-turn").hidden, true, "a finished list still offered a turn");

  // Reverse hears each thread in its own order and then carries on up Main, so the
  // later reply is never a banner and the older plain message is never stranded.
  const reverse = await archivedThreadPage("reverse", "main", ["203"], { oldUnread: true });
  await rowWithId(reverse, "205").dispatch("click", {}); await reverse.settle();
  for (let reads = 0; reads < 5; reads += 1) {
    await hearThreadReadOut(reverse);
    assert.equal(reverse.el("autoplay-turn").hidden, true,
      `a reverse sweep offered a turn with ${deviceWords(reverse).at(-1)} still to come`);
  }
  assert.deepEqual(deviceWords(reverse), ["Later plain unread.", "Second thread reply.", "First unread reply.",
    "Later unread reply.", "Old plain message."],
  "a reverse sweep didn't finish the threads and the list behind them");
  assert.equal(reverse.el("status").text(), "Autoplay: nothing unread above.");

  // Hide read takes the finished row and both roots off Main, and Fold read folds
  // them into a run, so the return has no origin row to measure from in either. Its
  // neighbours in the list the sweep left say where it stood, and the chain is the same.
  for (const readMode of ["Hide read", "Fold read"]) {
    const page = await archivedThreadPage("reverse", "main", ["203"], { oldUnread: true, readMode });
    await rowWithId(page, "205").dispatch("click", {}); await page.settle();
    for (let reads = 0; reads < 5; reads += 1) await hearThreadReadOut(page);
    assert.deepEqual(deviceWords(page), ["Later plain unread.", "Second thread reply.", "First unread reply.",
      "Later unread reply.", "Old plain message."], `${readMode} lost the sweep on its way back`);
    assert.equal(page.el("status").text(), "Autoplay: nothing unread above.");
    const ahead = await archivedThreadPage("1", "main", ["203"], { oldUnread: true, readMode });
    await rowWithId(ahead, "200").dispatch("click", {}); await ahead.settle();
    for (let reads = 0; reads < 5; reads += 1) await hearThreadReadOut(ahead);
    assert.equal(deviceWords(ahead).at(-1), "Later plain unread.", `${readMode} stopped a forward sweep in a thread`);
    assert.equal(ahead.el("status").text(), "Autoplay: nothing unread below.");
  }

  // Next past the last reply finishes the thread as hearing it out does, return and all.
  const stepped = await archivedThreadPage("1", "main", ["203"], { oldUnread: true });
  await rowWithId(stepped, "200").dispatch("click", {}); await stepped.settle();
  await hearThreadReadOut(stepped); await hearThreadReadOut(stepped);
  await stepped.el("read-next").click(); await stepped.settle();
  assert.equal(deviceWords(stepped).at(-1), "Second thread reply.",
    "Next past a thread's end didn't come back to Main");
});

test("#3416 reverse-autoplay-unread: Back comes out of a thread to the older unread, so K presses still land K back", async () => {
  // One press per unread unit, threads included, and nothing marked read on the way:
  // the plain row and both threads stand exactly as Back found them.
  const page = await archivedThreadPage("reverse", "main", ["203"], { oldUnread: true });
  await rowWithId(page, "205").dispatch("click", {}); await page.settle();
  for (let presses = 0; presses < 3; presses += 1) {
    await page.el("read-prev").click(); await page.settle();
  }
  assert.deepEqual(deviceWords(page), ["Later plain unread.", "Second thread reply.", "First unread reply.",
    "Old plain message."], "Back didn't walk out of the threads it opened");
  assert.deepEqual(page.dismissCalls, [], "Back marked something read on its way through the threads");
  await page.el("read-prev").click(); await page.settle();
  assert.equal(deviceWords(page).at(-1), "Old plain message.", "Back with nothing older didn't stay put");

  // A pause travels out of the thread too: the older message is cued held, and it's
  // the row standing read in Main until Resume speaks it.
  const held = await archivedThreadPage("reverse", "main", ["203", "204"], { oldUnread: true });
  await rowWithId(held, "205").dispatch("click", {}); await held.settle();
  await held.el("read-prev").click(); await held.settle();
  await held.el("read-aloud").click(); await held.settle();
  const spoken = held.deviceSpeech.utterances.length;
  await held.el("read-prev").click(); await held.settle();
  assert.equal(held.deviceSpeech.utterances.length, spoken, "a paused Back out of a thread started the voice");
  assert.equal(held.el("read-aloud-label").text(), "Resume");
  assert.equal(rowWithId(held, "200").getAttribute("data-reading"), "true",
    "the held older message isn't the row standing read");
  await held.el("read-aloud").click(); await held.settle();
  assert.equal(deviceWords(held).at(-1), "Old plain message.", "Resume didn't speak the cued message");

  // The cloud voice, held through the same exit.
  const cloud = await archivedThreadPage("reverse", "main", ["203", "204"], { oldUnread: true, cloud: true });
  await rowWithId(cloud, "205").dispatch("click", {}); await cloud.settle();
  await cloud.el("read-prev").click(); await cloud.settle();
  assert.equal(rowWithId(cloud, "208").getAttribute("data-reading"), "true", "cloud Back didn't open the thread");
  await cloud.el("read-aloud").click(); await cloud.settle();
  await cloud.el("read-prev").click(); await cloud.settle();
  assert.equal(rowWithId(cloud, "200").getAttribute("data-reading"), "true",
    "a held cloud Back didn't land on the older unread");
  assert.equal(cloud.audio.state, "suspended", "Back out of a thread started cloud audio while paused");
  assert.equal(cloud.el("read-aloud-label").text(), "Resume");
  await cloud.el("read-aloud").click(); await cloud.settle();
  assert.equal(cloud.audio.state, "running");

  // Nothing older anywhere: the press stays in the thread it was in, at its first
  // unread reply, rather than leaving the reader in Main with a banner about it.
  const oldest = await archivedThreadPage("reverse", "main", ["203", "204"]);
  await rowWithId(oldest, "205").dispatch("click", {}); await oldest.settle();
  await oldest.el("read-prev").click(); await oldest.settle();
  await oldest.el("read-prev").click(); await oldest.settle();
  assert.equal(deviceWords(oldest).at(-1), "First unread reply.", "Back with nothing older left the thread");
  assert.equal(rowWithId(oldest, "208").getAttribute("data-reading"), "true");
  assert.equal(oldest.el("autoplay-turn").hidden, true);
});

test("#3416 reverse-autoplay-unread: the banner after a thread counts the list behind it, and its turn finishes that list", async () => {
  // Forward through the second thread, with a plain message and the first thread
  // standing above its root: two rows, which is the banner's unit whatever the
  // thread holds. The turn then opens the first thread and comes back out of it.
  const forward = await archivedThreadPage("1", "main", ["205"], { oldUnread: true });
  await rowWithId(forward, "203").dispatch("click", {}); await forward.settle();
  await hearThreadReadOut(forward); await hearThreadReadOut(forward);
  assert.deepEqual(deviceWords(forward), ["Second thread root.", "Second thread reply."]);
  assert.equal(forward.el("autoplay-turn").hidden, false, "unread above the root raised no banner");
  assert.equal(forward.el("autoplay-turn-words").text(), "Nothing unread below · 2 unread above",
    "the banner counted the thread the sweep had just finished instead of Main");
  await forward.el("autoplay-turn-go").click(); await forward.settle();
  for (let reads = 0; reads < 3; reads += 1) await hearThreadReadOut(forward);
  assert.deepEqual(deviceWords(forward), ["Second thread root.", "Second thread reply.", "First unread reply.",
    "Later unread reply.", "Old plain message."], "the turn didn't finish what its count promised");
  assert.equal(forward.el("status").text(), "Autoplay: nothing unread above.");
  assert.equal(forward.el("autoplay-turn").hidden, true, "a read thread was offered again below");

  // The same the other way: a root heard out into its thread in reverse, with the
  // second thread and a plain row below it.
  const reverse = await archivedThreadPage("reverse", "main", ["203"], { rootUnread: true });
  await rowWithId(reverse, "201").dispatch("click", {}); await reverse.settle();
  for (let reads = 0; reads < 3; reads += 1) await hearThreadReadOut(reverse);
  assert.equal(reverse.el("autoplay-turn-words").text(), "Nothing unread above · 2 unread below");
  await reverse.el("autoplay-turn-go").click(); await reverse.settle();
  await hearThreadReadOut(reverse); await hearThreadReadOut(reverse);
  assert.deepEqual(deviceWords(reverse), ["Archived thread root.", "First unread reply.", "Later unread reply.",
    "Second thread reply.", "Later plain unread."]);
  assert.equal(reverse.el("status").text(), "Autoplay: nothing unread below.");

  // A thread the reader opened by hand diverted nothing, so its sweep stays the
  // thread's own: reverse from its first unread reply offers the later one below,
  // even with unread standing in Main.
  const manual = await archivedThreadPage("reverse", "main", ["203", "204"], { oldUnread: true });
  await pickThread(manual, "thread:spaces/A/threads/one");
  manual.pure("setReadingMode(true)"); await manual.settle();
  await rowWithId(manual, "208").dispatch("click", {}); await manual.settle();
  await hearThreadReadOut(manual);
  assert.equal(manual.el("autoplay-turn-words").text(), "Nothing unread above · 1 unread below",
    "a hand-opened thread lost its own sweep");

  // And a read the reader starts in the other column while autoplay's thread stands
  // open isn't finished as that thread's: its banner is Main's, with the thread in it.
  const moved = await archivedThreadPage("reverse", "columns", ["203", "204"], { oldUnread: true, wide: true });
  await rowWithId(moved, "205").dispatch("click", {}); await moved.settle();
  await hearThreadReadOut(moved);
  assert.equal(deviceWords(moved).at(-1), "First unread reply.");
  await rowWithId(moved, "200").dispatch("click", {}); await moved.settle();
  await hearThreadReadOut(moved);
  assert.equal(moved.el("autoplay-turn-words").text(), "Nothing unread above · 1 unread below");
  await moved.el("autoplay-turn-go").click(); await moved.settle();
  assert.equal(deviceWords(moved).at(-1), "First unread reply.", "the turn didn't reopen the thread in Main");
});

test("#3416 reverse-autoplay-unread: cards and two columns come back to the list the thread was opened from", async () => {
  const cardsOf = (page) => [...page.el("side-cards").children].filter((row) => row.hasAttribute("data-card"));
  const tapCard = async (page, at) => {
    await cardsOf(page)[at].descendants().find((node) => node.hasClass("side-card")).click();
    await page.settle();
  };

  // The thread list, both ways: closing the thread brings the cards back, and the
  // second card is read from them rather than left unread behind a finished sweep.
  const list = await archivedThreadPage("1", "threads", ["203"]);
  await tapCard(list, 0);
  for (let reads = 0; reads < 4; reads += 1) await hearThreadReadOut(list);
  assert.deepEqual(deviceWords(list), ["Archived thread root.", "First unread reply.", "Later unread reply.",
    "Second thread reply."], "a card sweep stopped inside the first card's thread");
  assert.equal(list.el("status").text(), "Autoplay: nothing unread below.");

  const backwards = await archivedThreadPage("reverse", "threads", ["203"]);
  await tapCard(backwards, 1);
  for (let reads = 0; reads < 4; reads += 1) await hearThreadReadOut(backwards);
  assert.deepEqual(deviceWords(backwards), ["Second thread root.", "Second thread reply.", "First unread reply.",
    "Later unread reply."], "a reverse card sweep didn't come back to the cards");
  assert.equal(backwards.el("status").text(), "Autoplay: nothing unread above.");

  // Two columns from Main: the thread opens on the right and can stay there, since
  // Main was never taken off the screen, and the sweep carries on down the left.
  const desk = await archivedThreadPage("reverse", "columns", ["203"], { oldUnread: true, wide: true });
  await rowWithId(desk, "205").dispatch("click", {}); await desk.settle();
  for (let reads = 0; reads < 5; reads += 1) await hearThreadReadOut(desk);
  assert.deepEqual(deviceWords(desk), ["Later plain unread.", "Second thread reply.", "First unread reply.",
    "Later unread reply.", "Old plain message."], "two columns stranded what the left column still showed");
  assert.equal(desk.el("status").text(), "Autoplay: nothing unread above.");

  // Two columns from the cards on the right, which the thread does replace: the
  // return closes it, the cards come back with the first one read, and the plain
  // message in Main isn't the cards' sweep to read.
  const right = await archivedThreadPage("1", "columns", ["203"], { wide: true });
  await right.documentEvent("pointerdown", { target: cardsOf(right)[0], pointerType: "mouse" });
  await right.settle();
  await tapCard(right, 0);
  for (let reads = 0; reads < 4; reads += 1) await hearThreadReadOut(right);
  assert.deepEqual(deviceWords(right), ["Archived thread root.", "First unread reply.", "Later unread reply.",
    "Second thread reply."], "the right column's cards didn't get their sweep back");
  assert.equal(right.el("status").text(), "Autoplay: nothing unread below.");
  assert.deepEqual(cardsOf(right).map((card) => card.hasAttribute("data-thread-read")), [true, true],
    "the cards didn't come back read");
});

test("#3416 reverse-autoplay-unread: a thread that arrives read or holding only the owner's words doesn't strand the sweep", async () => {
  // Replies no view had brought, read on another device between Main's read and the
  // opening: the sweep leaves the thread again and reaches the plain message behind
  // it, both ways, rather than stopping inside a thread with nothing in it.
  const reverse = await archivedThreadPage("reverse", "main", ["203", "204", "208", "209"],
    { oldUnread: true, unheld: true });
  assert.ok(rowWithId(reverse, "201").hasAttribute("data-unread-replies"), "the premise lost its unread chip");
  await rowWithId(reverse, "205").dispatch("click", {}); await reverse.settle();
  await hearThreadReadOut(reverse);
  assert.deepEqual(deviceWords(reverse), ["Later plain unread.", "Old plain message."],
    "an empty opening stranded the plain message above it");
  await hearThreadReadOut(reverse);
  assert.equal(reverse.el("status").text(), "Autoplay: nothing unread above.");
  assert.equal(reverse.el("autoplay-turn").hidden, true,
    "the empty thread was counted below by its stale reported count");

  const forward = await archivedThreadPage("1", "main", ["203", "208", "209"], { oldUnread: true, unheld: true });
  await rowWithId(forward, "200").dispatch("click", {}); await forward.settle();
  for (let reads = 0; reads < 3; reads += 1) await hearThreadReadOut(forward);
  assert.deepEqual(deviceWords(forward), ["Old plain message.", "Second thread reply.", "Later plain unread."],
    "an empty opening stopped a forward sweep short of everything below it");
  assert.equal(forward.el("status").text(), "Autoplay: nothing unread below.");

  // The owner's own replies, which the fold can't judge before the thread is drawn:
  // the banner counts the thread, its click marks his words read, and the sweep
  // carries on to the plain message beyond it.
  const own = await archivedThreadPage("1", "main", ["203", "204"], { oldUnread: true, unheld: true, ownerReplies: true });
  await rowWithId(own, "205").dispatch("click", {}); await own.settle();
  await hearThreadReadOut(own);
  assert.equal(own.el("autoplay-turn-words").text(), "Nothing unread below · 2 unread above");
  await own.el("autoplay-turn-go").click(); await own.settle();
  assert.deepEqual(deviceWords(own), ["Later plain unread.", "Old plain message."],
    "an own-only thread stopped the turn its own count had offered");
  assert.ok(own.dismissCalls.some((call) => call.messages.includes("208") && call.messages.includes("209")),
    "the owner's own replies in the drawn thread weren't marked read");
  await hearThreadReadOut(own);
  assert.equal(own.el("status").text(), "Autoplay: nothing unread above.");
  assert.equal(own.el("autoplay-turn").hidden, true);

  // Where his thread was all that stood that way, the sweep says so plainly in Main
  // instead of leaving the reader in the thread claiming it held nothing.
  const only = await archivedThreadPage("1", "main", ["203", "204"], { unheld: true, ownerReplies: true });
  await rowWithId(only, "205").dispatch("click", {}); await only.settle();
  await hearThreadReadOut(only);
  await only.el("autoplay-turn-go").click(); await only.settle();
  assert.deepEqual(deviceWords(only), ["Later plain unread."]);
  assert.ok(only.dismissCalls.some((call) => call.messages.includes("208") && call.messages.includes("209")));
  assert.equal(only.el("status").text(), "Autoplay: nothing unread above.");
  assert.ok(rowWithId(only, "205"), "the sweep left the reader inside an empty thread");

  // A root heard out into its own empty thread, with unread only behind it: the
  // banner is measured without the thread, and its turn doesn't offer it back.
  const root = await archivedThreadPage("1", "main", ["203", "204", "205", "208", "209"],
    { oldUnread: true, rootUnread: true, unheld: true });
  await rowWithId(root, "201").dispatch("click", {}); await root.settle();
  await hearThreadReadOut(root);
  assert.equal(root.el("autoplay-turn-words").text(), "Nothing unread below · 1 unread above",
    "an empty thread raised no banner for what stood behind it");
  await root.el("autoplay-turn-go").click(); await root.settle();
  assert.equal(deviceWords(root).at(-1), "Old plain message.");
  await hearThreadReadOut(root);
  assert.equal(root.el("status").text(), "Autoplay: nothing unread above.");
  assert.equal(root.el("autoplay-turn").hidden, true);

  // Back into an empty thread while held reaches the older message held, and a Back
  // whose only older row is empty offers the plain row below rather than doing nothing.
  const held = await archivedThreadPage("reverse", "main", ["203", "204", "208", "209"],
    { oldUnread: true, unheld: true });
  await rowWithId(held, "205").dispatch("click", {}); await held.settle();
  await held.el("read-aloud").click(); await held.settle();
  await held.el("read-prev").click(); await held.settle();
  assert.deepEqual(deviceWords(held), ["Later plain unread."], "a paused Back past an empty thread spoke");
  assert.equal(held.el("read-aloud-label").text(), "Resume");
  assert.equal(rowWithId(held, "200").getAttribute("data-reading"), "true");
  await held.el("read-aloud").click(); await held.settle();
  assert.equal(deviceWords(held).at(-1), "Old plain message.");

  const stranded = await archivedThreadPage("reverse", "main", ["203", "204", "208", "209"], { unheld: true });
  await rowWithId(stranded, "205").dispatch("click", {}); await stranded.settle();
  await stranded.el("read-prev").click(); await stranded.settle();
  assert.equal(stranded.el("autoplay-turn-words").text(), "Nothing unread above · 1 unread below",
    "Back past an empty thread said nothing about the row below it");
  await stranded.el("autoplay-turn-go").click(); await stranded.settle();
  assert.equal(deviceWords(stranded).at(-1), "Later plain unread.");
});

test("`#3448 reader-bar-view-buttons`: the document jumps belong to the open document, in both directions of every switch", async () => {
  // The owner found Mention and Discussion beside Pace in Channel and
  // couldn't tell what either did there, because neither belongs there:
  // the Documents view showed them on an open and hid them only on its
  // own list, so every other view inherited them. One owner decides the
  // pane now, and this walks each switch away and back.
  const page = devicePage();
  await openWiredDocument(page);
  assert.equal(page.el("doc-jumps").hidden, false, "the open document lost its jumps");
  for (const view of ["discord", "voice", "transcripts", "discord"]) {
    await chooseMode(page, view);
    await page.settle();
    assert.equal(page.el("doc-jumps").hidden, true,
      `the jumps leaked into ${view} with the document still open behind it`);
    await chooseMode(page, "docs");
    await page.settle();
    assert.equal(page.el("doc-jumps").hidden, false,
      `coming back from ${view} left the reader without its jumps`);
    assert.equal(page.el("docs-reader").hidden, false, `coming back from ${view} lost the reader`);
  }
  // The list isn't the reader, and a switch from the list carries nothing.
  await page.el("doc-back").click();
  await page.settle();
  if (page.tab() !== "docs") { await chooseMode(page, "docs"); await page.settle(); }
  assert.equal(page.el("doc-jumps").hidden, true, "the Documents list kept the reader's jumps");
  await chooseMode(page, "discord");
  await page.settle();
  assert.equal(page.el("doc-jumps").hidden, true, "Channel grew jumps from the list");
});

// --- `#3505 reader-exact-resume`: the exact paragraph and sentence, across every crossing -------

/** The sentences the device-voice reload walks: one utterance each, none too short to stand alone. */
const RESUME_SENTENCES = [
  "The first sentence of the deployment note names the lane and its owner.",
  "The second sentence keeps the rollout window and the checklist together.",
  "The third sentence is the one the reader was on when the page went away.",
  "The fourth sentence records the fallback if the lane stays red tonight.",
  "The fifth sentence closes the note and thanks everyone who was watching.",
];

/** A device-voice page reading `RESUME_SENTENCES`, left speaking sentence `at` (0-based). */
async function deviceReadAt(store, at, messages) {
  const page = devicePage(undefined, store);
  await signIn(page);
  const rows = await inReadingMode(page, messages);
  await rows[0].dispatch("click", {});
  await page.settle();
  for (let index = 0; index < at; index += 1) {
    page.deviceSpeech.utterances[index].end();
    await page.settle();
  }
  assert.equal(page.deviceSpeech.utterances.at(-1).text, RESUME_SENTENCES[at],
    "the premise: the read is not on the sentence the reload has to keep");
  return page;
}

/** `page` reloaded on the device voice, its window's storage kept where `sameWindow`. */
function deviceReload(page, store, messages, sameWindow = true) {
  return reloadWith(store, messages, (p) => {
    if (sameWindow) p.session = page.session;
    p.readAloud = DEVICE_SPEECH;
    p.enableDeviceSpeech();
  });
}

test("`#3505 reader-exact-resume`: a reload cues the device reader held at the exact sentence, and Resume says it", async () => {
  const store = new Map();
  const messages = [message({ id: "1000000000000000001", content: RESUME_SENTENCES.join(" ") }),
    message({ id: "1000000000000000002", author_id: "1000000000000000012", content: "A later message nobody read." })];
  const page = await deviceReadAt(store, 2, messages);

  // The page goes away mid-sentence, as a phone reclaiming the app takes it. A reload makes
  // no sound of its own — browsers don't let it — so the reader stands held where the voice
  // left off, and Resume is what says the sentence again.
  const again = deviceReload(page, store, messages);
  const rows = await reopenedChannel(again);
  await again.settle();
  assert.deepEqual(again.deviceSpeech.utterances, [], "the reload spoke before the reader asked it to");
  assert.equal(again.el("read-aloud-label").text(), "Resume", "the reload left no reader to resume");
  assert.equal(rows[0].getAttribute("data-reading"), "true", "the reloaded row is not the one being read");
  assert.equal(again.el("read-aloud").getAttribute("data-active"), "true", "the reload left reading mode");
  await again.el("read-aloud").click();
  await again.settle();
  assert.deepEqual(again.deviceSpeech.utterances.map((one) => one.text), [RESUME_SENTENCES[2]],
    "Resume after the reload did not say the exact sentence the page left on");
  again.deviceSpeech.utterances[0].end();
  await again.settle();
  assert.equal(again.deviceSpeech.utterances.at(-1).text, RESUME_SENTENCES[3],
    "the resumed read did not go on from the sentence it resumed at");

  // A brand-new window on the same device finds the same place: the record is the device's
  // too, as the UI record is, and this window's own copy only decides a reload of it.
  const fresh = deviceReload(again, store, messages, false);
  await reopenedChannel(fresh);
  await fresh.settle();
  assert.equal(fresh.el("read-aloud-label").text(), "Resume", "a fresh window found no reader");
  await fresh.el("read-aloud").click();
  await fresh.settle();
  assert.equal(fresh.deviceSpeech.utterances.at(-1).text, RESUME_SENTENCES[3],
    "a fresh window resumed somewhere other than where the last window left the read");
});

test("`#3505 reader-exact-resume`: a stopped or finished read leaves nothing for a reload to restore", async () => {
  const messages = [message({ id: "1000000000000000001", content: RESUME_SENTENCES.join(" ") })];
  // Stopped by the reader, mid-sentence.
  const stoppedStore = new Map();
  const stopped = await deviceReadAt(stoppedStore, 1, messages);
  await stopped.el("read-aloud-stop").click();
  await stopped.settle();
  const stoppedAgain = deviceReload(stopped, stoppedStore, messages);
  await reopenedChannel(stoppedAgain);
  await stoppedAgain.settle();
  assert.notEqual(stoppedAgain.el("read-aloud-label").text(), "Resume",
    "a read the reader stopped came back on the reload");
  assert.deepEqual(stoppedAgain.deviceSpeech.utterances, []);

  // Heard to its end, and archived by it.
  const doneStore = new Map();
  const done = await deviceReadAt(doneStore, 4, messages);
  done.deviceSpeech.utterances.at(-1).end();
  await done.settle();
  const doneAgain = deviceReload(done, doneStore, messages);
  await reopenedChannel(doneAgain);
  await doneAgain.settle();
  assert.notEqual(doneAgain.el("read-aloud-label").text(), "Resume",
    "a read heard to its end came back on the reload");
});

test("`#3505 reader-exact-resume`: a damaged or foreign reader record restores nothing and throws nothing", async () => {
  const messages = [message({ id: "1000000000000000001", content: RESUME_SENTENCES.join(" ") })];
  const store = new Map();
  const page = await deviceReadAt(store, 2, messages);
  const key = [...store.keys()].find((one) => String(one).includes("reader-place"));
  assert.ok(key, "the premise: the read wrote no place down");
  const kept = JSON.parse(store.get(key));
  for (const [why, record] of [
    ["damaged", "{not json"],
    ["another credential", JSON.stringify({ ...kept, identity: "someone-else" })],
    ["another channel", JSON.stringify({ ...kept, channel: "9990000000000000009" })],
    ["another voice", JSON.stringify({ ...kept, playback: "audio", voice: "audio|agent|" })],
    ["a chosen catalogue voice", JSON.stringify({ ...kept, playback: "audio", voice: "audio|wit|Ada" })],
    ["a place hours old", JSON.stringify({ ...kept, at: kept.at - 2 * 60 * 60 * 1000 - 1 })],
    ["a place past the message", JSON.stringify({ ...kept, parts: ["9990000000000000009"], id: "9990000000000000009" })],
  ]) {
    const copy = new Map(store);
    copy.set(key, record);
    const again = reloadWith(copy, messages, (p) => {
      p.session = new Map([[key, record]]);
      p.readAloud = DEVICE_SPEECH;
      p.enableDeviceSpeech();
    });
    await reopenedChannel(again);
    await again.settle();
    assert.notEqual(again.el("read-aloud-label").text(), "Resume", `${why}: the record restored a reader anyway`);
    assert.deepEqual(again.deviceSpeech.utterances, [], `${why}: something spoke`);
    assert.equal(again.el("error").textContent, "", `${why}: the record put an error on the page`);
  }
});

/** Three paragraphs of three sentences each, as the server renders and lists them. */
const RESUME_PARAGRAPHS = [
  "Alpha one opens the first paragraph here. Alpha two keeps its thought going on. Alpha three closes the first paragraph down.",
  "Bravo one opens the second paragraph here. Bravo two is the sentence being heard. Bravo three closes the second one down.",
  "Charlie one opens the third paragraph here. Charlie two keeps its thought going on. Charlie three closes the whole note down.",
];
const RESUME_BLOCKS = RESUME_PARAGRAPHS.map((text) => ({ kind: "paragraph", spoken: true, chars: text.length }));
const resumeMessages = () => [message({ id: BLOCKED_ID, content: RESUME_PARAGRAPHS.join("\n\n"),
  content_html: RESUME_PARAGRAPHS.map((text) => `<p>${text}</p>`).join("\n") + "\n" })];

/** Arm a page for the cloud resume fixture: streamed audio, highlights and the three paragraphs. */
function armCloudResume(p) {
  p.enableStreamedAudio();
  p.enableAbort();
  p.speechBlocks[BLOCKED_ID] = RESUME_BLOCKS;
  return p.enableHighlights();
}

/**
 * A cloud page reading the long message, taken `heard` seconds (raw audio clock) into its
 * second paragraph, whose two seconds arrived whole. `before` runs after sign-in, for a pace
 * the read is asked for under.
 */
async function cloudReadInBravo(page, messages, highlights, heard = 1, before = null) {
  await signIn(page);
  if (before) await before(page);
  const rows = await inReadingMode(page, messages);
  await rows[0].dispatch("click", {});
  await page.settle();
  await page.el("read-next").click();
  await page.settle();
  const stream = page.audioStreams.at(-1);
  assert.equal(blockOf(stream.url), "1", "the premise: Next didn't reach the second paragraph");
  stream.controller.bytes(joined(wavHeader(1000, 1), pcm(...new Array(2000).fill(0x2000))));
  await page.settle();
  stream.controller.drop();
  await page.settle();
  const speech = [...page.audio.sources].filter((source) => source.buffer.getChannelData(0)[0] !== 0).at(-1);
  page.audio.currentTime = speech.startedAt + heard;
  page.expireTimers(150);
  await page.settle();
  return { rows, speech, highlights };
}

/** Type a pace into its box, as the reader does. */
async function typePace(page, pace) {
  const box = page.el("read-speed-box");
  box.value = String(pace);
  await box.dispatch("change");
  await page.settle();
  assert.equal(box.value, `${pace}%`, `the premise: the pace isn't ${pace}%`);
}

test("`#3505 reader-exact-resume`: a reload cues the cloud reader at its exact paragraph and sentence, dropping only what was heard", async () => {
  const store = new Map();
  const messages = resumeMessages();
  const page = newPage(store);
  const highlights = armCloudResume(page);
  // One second of the second paragraph is heard: its middle, in its second sentence.
  await cloudReadInBravo(page, messages, highlights);
  assert.equal(litSentence(highlights), "Bravo two is the sentence being heard.",
    "the premise: the voice isn't in the second paragraph's second sentence");

  // The reload. The reader stands held in the second paragraph with its sentence lit, and
  // the cue bought no audio at all: preparing a ticket names the blocks for nothing, and a
  // reader who never resumes mustn't be charged for the block. Resume is the ask.
  let againHighlights = null;
  const again = reloadWith(store, messages, (p) => {
    p.session = page.session;
    againHighlights = armCloudResume(p);
  });
  const againRows = await reopenedChannel(again);
  await again.settle();
  assert.equal(again.el("read-aloud-label").text(), "Resume", "the reload left no cloud reader to resume");
  assert.equal(again.el("read-steer-count").text(), "2 of 3", "the reload cued another paragraph");
  assert.equal(litBlock(againRows[0]), `p:${RESUME_PARAGRAPHS[1]}`, "the reload lit another paragraph");
  assert.equal(litSentence(againHighlights), "Bravo two is the sentence being heard.",
    "the reload didn't light the exact sentence the voice left on");
  assert.deepEqual(again.audioStreams, [], "the reload bought audio before any gesture");
  assert.deepEqual(again.speakCalls, [], "the reload bought the whole message before any gesture");
  assert.equal(again.audio.state, "suspended", "the reload started the audio clock unasked");

  // One press of Resume asks for that paragraph, named a resume rather than a fresh tap,
  // and the same two seconds arrive again. Exactly the second already heard is dropped, so
  // what stands scheduled is the second that wasn't — no earlier sentence, and none skipped.
  await again.el("read-aloud").click();
  await again.settle();
  const resumed = again.audioStreams.at(-1);
  assert.ok(resumed, "Resume asked for no audio");
  assert.equal(blockOf(resumed.url), "1", "Resume asked for another paragraph");
  assert.equal(reasonOf(resumed.url), "resume", "the ask doesn't name itself a resume");
  resumed.controller.bytes(joined(wavHeader(1000, 1), pcm(...new Array(2000).fill(0x2000))));
  await again.settle();
  resumed.controller.drop();
  await again.settle();
  const kept = [...again.audio.sources].filter((source) => source.buffer.getChannelData(0)[0] !== 0);
  assert.deepEqual(kept.map((source) => source.buffer.length), [1000],
    "the resumed paragraph didn't drop exactly what had been heard");
  assert.equal(again.audio.state, "running", "Resume didn't start the cued paragraph");
  assert.equal(again.el("read-aloud-label").text(), "Pause");
});

test("`#3505 reader-exact-resume`: a drill-in after the clock crosses a paragraph captures that paragraph, not the one a timer last announced", async () => {
  const { page, due } = await readScheduledMinutesAhead();
  // Ten seconds into the second block. No announcement wakeup has run — on a loaded phone
  // that timer is exactly what arrives late — so the segment a timer last named is still
  // the first block, while the audio clock knows better.
  page.audio.currentTime = due[1] + 10;
  const snapshot = page.pure("readAloudOwner().readerSnapshot()");
  assert.equal(snapshot.block, 1, "the capture named the paragraph the voice had already left");
  assert.equal(snapshot.heardMs, 10_000, "the capture didn't keep how much of that paragraph was heard");
  assert.equal(snapshot.heardDone, false);

  // And what the switch resumes is that paragraph from there. The old capture said the first
  // block was heard whole and carried its whole minute of heard time into the next one, so
  // the resumed read dropped the second paragraph entire.
  assert.equal(page.pure(`readAloudOwner().resumeReader(${JSON.stringify(snapshot)})`), true);
  await page.settle();
  const resumed = page.audioStreams.at(-1);
  assert.equal(blockOf(resumed.url), "1", "the switch resumed another paragraph");
  assert.equal(reasonOf(resumed.url), "view-switch");
  resumed.controller.bytes(joined(wavHeader(10, 1), pcm(...new Array(600).fill(0x2000))));
  await page.settle();
  resumed.controller.drop();
  await page.settle();
  const kept = [...page.audio.sources].filter((source) => source.buffer.getChannelData(0)[0] !== 0).at(-1);
  assert.equal(kept.buffer.length, 500, "the resumed paragraph didn't drop exactly its ten heard seconds");
  assert.equal(page.el("read-steer-count").text(), "2 of 3");
});

test("`#3505 reader-exact-resume`: a read held while its jump was still loading carries its target and its hold", async () => {
  const { page, rows } = await blockedRead();
  await rows[0].dispatch("click", {});
  await page.settle();
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(page.el("read-aloud-label").text(), "Resume", "the premise: the read isn't held");
  // Next while held, with the re-prepare held open: the paint stands on the second block and
  // no audio exists yet, which is when a drill-in used to capture the top of the message,
  // unheld.
  page.setClock(page.clock() + 601_000);
  let releasePrepare = () => {};
  page.prepareHold = () => new Promise((resolve) => { releasePrepare = resolve; });
  await page.el("read-next").click();
  const snapshot = page.pure("readAloudOwner().readerSnapshot()");
  assert.equal(snapshot.block, 1, "the pending jump's target wasn't captured");
  assert.equal(snapshot.paused, true, "a held read was captured as playing");
  assert.deepEqual([...snapshot.parts], [BLOCKED_ID]);
  releasePrepare();
  page.prepareHold = null;
  await page.settle();
  assert.equal(page.el("read-aloud-label").text(), "Resume", "the jump didn't cue up held");
});

test("`#3505 reader-exact-resume`: a pause in an earlier paragraph can't outvote the clock, and pagehide keeps the exact heard time", async () => {
  const { page, due } = await readScheduledMinutesAhead();
  // Held fifty seconds into the first block, resumed, and then taken ten seconds into the
  // second with no wakeup run. The pause's fields belonged to the first paragraph; carrying
  // them forward would have dropped fifty seconds of a paragraph only ten seconds heard.
  page.audio.currentTime = due[0] + 50;
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(page.el("read-aloud-label").text(), "Resume", "the premise: the read isn't held");
  await page.el("read-aloud").click();
  await page.settle();
  page.audio.currentTime = due[1] + 10;
  const snapshot = page.pure("readAloudOwner().readerSnapshot()");
  assert.equal(snapshot.block, 1);
  assert.equal(snapshot.heardMs, 10_000, "an earlier paragraph's pause named this one's place");

  // The page's last moments write the exact heard time, not the sentence tick's last look.
  page.audio.currentTime = due[1] + 12.345;
  for (const listener of page.windowListenersFor("pagehide")) listener({});
  const kept = JSON.parse([...page.session.entries()].find(([key]) => String(key).includes("reader-place"))[1]);
  assert.equal(kept.block, 1);
  assert.equal(kept.heardMs, 12_345, "pagehide didn't keep exactly what had been heard");
});

test("`#3505 reader-exact-resume`: an accidental document link and Back leave the reader just where it was, except paused", async () => {
  // The owner's own accident, walked as he makes it: a long message playing in its second
  // paragraph, a document link inside that message tapped with partial attention, then Back.
  // The first cut of this issue carried a thread drill-in and called that the case; entering
  // Documents stopped a message read outright, and the stop erased the place the reload work
  // had just taught the page to keep, so this walk fails on that tip and on the base alike.
  const key = "github:octo/widgets@main:docs/guide.md";
  const href = "https://github.com/octo/widgets/blob/main/docs/guide.md";
  const messages = [message({ id: BLOCKED_ID, content: RESUME_PARAGRAPHS.join("\n\n"),
    content_html: `<p>${RESUME_PARAGRAPHS[0]}</p>\n<p>${RESUME_PARAGRAPHS[1]}</p>\n` +
      `<p>Charlie one opens the third paragraph here, and <a href="${href}" data-doc="${key}" ` +
      `target="_blank" rel="noopener noreferrer nofollow">the guide</a> is linked from it. ` +
      "Charlie two keeps its thought going on. Charlie three closes the whole note down.</p>\n" })];
  const page = newPage(new Map(), SCRIPT, (p) => p.enableHistory());
  const highlights = armCloudResume(page);
  page.documents = [{ key, title: "The guide", content: "# The guide\n\nAll the words.\n", outline: ["The guide"] }];
  await cloudReadInBravo(page, messages, highlights);
  assert.equal(litSentence(highlights), "Bravo two is the sentence being heard.",
    "the premise: the voice isn't mid-paragraph when the link is tapped");
  assert.equal(page.el("read-aloud-label").text(), "Pause", "the premise: the read isn't playing");
  const streamsBefore = page.audioStreams.length;

  // The accidental tap, on the link itself.
  const link = rowWithId(page, BLOCKED_ID).descendants().find((node) => node.tagName === "a");
  assert.ok(link, "fixture: the long message drew no document link");
  const tap = { button: 0, prevented: false, preventDefault() { this.prevented = true; }, stopPropagation() {} };
  await link.dispatch("click", tap);
  await page.settle();
  assert.equal(tap.prevented, true, "the document link was left to the browser");
  await untilDeepLink(page, () => !page.el("docs-reader").hidden && page.el("doc-title").text().includes("The guide"));
  assert.equal(page.tab(), "docs", "the link didn't drill into the document view");
  assert.equal(page.pure("readAloudOwner().nowPlaying"), null, "the message kept playing over the document");
  assert.equal(page.pure("readAloudOwner().readingMode"), false, "Documents kept the channel's reading mode");

  // Back, the reader's own. The reader stands just where it left off, except paused: the
  // same paragraph counted and lit, its exact sentence lit inside it, reading mode back, and
  // no audio bought for a Resume nobody has pressed yet.
  await page.browserBack();
  await untilDeepLink(page, () => !page.el("pane-discord").hidden && page.el("read-aloud-label").text() === "Resume");
  await page.settle();
  assert.equal(page.tab(), "discord", "Back landed somewhere other than the channel");
  assert.equal(page.el("read-aloud-label").text(), "Resume", "Back left no reader to resume");
  assert.equal(page.el("read-aloud").getAttribute("data-active"), "true", "Back left reading mode off");
  assert.equal(page.el("read-steer-count").text(), "2 of 3", "Back cued another paragraph");
  assert.equal(litBlock(rowWithId(page, BLOCKED_ID)), `p:${RESUME_PARAGRAPHS[1]}`,
    "Back lit another paragraph than the one being heard");
  assert.equal(litSentence(highlights), "Bravo two is the sentence being heard.",
    "Back didn't light the exact sentence the voice left on");
  assert.equal(page.audioStreams.length, streamsBefore, "the return bought audio before Resume");
  assert.equal(page.audio.state, "suspended", "the return started the audio clock unasked");
  assert.deepEqual(page.dismissCalls, [], "the accident archived the message");

  // A single press of Resume, and only that: the same paragraph, from the second already
  // heard, so the long message isn't started again and nothing is skipped.
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(page.audioStreams.length, streamsBefore + 1, "Resume didn't ask for exactly one block");
  const resumed = page.audioStreams.at(-1);
  assert.equal(blockOf(resumed.url), "1", "Resume asked for another paragraph");
  assert.equal(reasonOf(resumed.url), "resume");
  resumed.controller.bytes(joined(wavHeader(1000, 1), pcm(...new Array(2000).fill(0x2000))));
  await page.settle();
  resumed.controller.drop();
  await page.settle();
  const scheduled = [...page.audio.sources].filter((source) => source.buffer.getChannelData(0)[0] !== 0).at(-1);
  assert.equal(scheduled.buffer.length, 1000,
    "Resume didn't drop exactly the second that had been heard before the accident");
  assert.equal(page.audio.state, "running");
  assert.equal(page.el("read-aloud-label").text(), "Pause");
});

test("`#3505 reader-exact-resume`: on a Bluetooth route the sentence and the heard time read the speaker clock", async () => {
  // A headset renders a quarter of a second before it speaks. The paragraph was always judged
  // with that latency out, and the sentence and the heard milliseconds weren't, so one snapshot
  // could name two sentences and a resume dropped a word nobody had heard.
  const page = newPage(new Map());
  const highlights = armCloudResume(page);
  // 0.85 s rendered of a two-second paragraph whose first sentence ends near 0.71 s: the raw
  // clock is into Bravo two, and the speaker, 250 ms behind it, is still on Bravo one.
  await cloudReadInBravo(page, resumeMessages(), highlights, 0);
  page.audio.outputLatency = 0.25;
  const speech = [...page.audio.sources].filter((source) => source.buffer.getChannelData(0)[0] !== 0).at(-1);
  page.audio.currentTime = speech.startedAt + 0.85;
  page.expireTimers(150);
  await page.settle();
  assert.equal(litSentence(highlights), "Bravo one opens the second paragraph here.",
    "the light ran a quarter of a second ahead of the speaker");
  const snapshot = page.pure("readAloudOwner().readerSnapshot()");
  assert.equal(snapshot.block, 1);
  assert.equal(snapshot.sentence, 0, "the kept sentence came from another clock than the light");
  assert.equal(snapshot.heardMs, 600, "the kept place counted audio the headset hadn't spoken yet");

  // The boundary a timer hasn't announced, judged the same way: ten seconds heard in the
  // second block while the raw clock stands a quarter of a second past that.
  const ahead = await readScheduledMinutesAhead({ outputLatency: 0.25 });
  ahead.page.audio.currentTime = ahead.due[1] + 10.25;
  const crossed = ahead.page.pure("readAloudOwner().readerSnapshot()");
  assert.equal(crossed.block, 1);
  assert.equal(crossed.heardMs, 10_000, "a crossing capture dropped the route's latency unheard");
  // And a press steps from the paragraph being heard, not the one a timer last announced:
  // its own page, since the capture above already put that read in the right block.
  const stepping = await readScheduledMinutesAhead();
  stepping.page.audio.currentTime = stepping.due[1] + 10;
  await stepping.page.el("read-next").click();
  await stepping.page.settle();
  assert.equal(blockOf(stepping.page.audioStreams.at(-1).url), "2",
    "Next stepped from the paragraph the voice had already left");
});

test("`#3505 reader-exact-resume`: a pace changed while held resumes at the words heard, and another cloud voice restores nothing", async () => {
  const store = new Map();
  const messages = resumeMessages();
  const page = newPage(store);
  const highlights = armCloudResume(page);
  await cloudReadInBravo(page, messages, highlights, 1, (p) => typePace(p, 100));
  // Held one second into the second paragraph, and only then is the pace doubled. The held
  // read waits for its resume, as `#567` has it do, which is exactly where the old record lost
  // the plot: it kept a thousand milliseconds and said nothing about what pace they were.
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(page.el("read-aloud-label").text(), "Resume", "the premise: the read isn't held");
  await typePace(page, 200);
  page.expireTimers(sourceConstant("READ_SPEED_SETTLE_MS"));
  await page.settle();
  const key = [...store.keys()].find((one) => String(one).includes("reader-place"));
  const kept = JSON.parse(store.get(key));
  assert.equal(kept.pace, 100, "the record didn't name the pace its milliseconds were measured at");
  assert.equal(kept.voice, "audio|agent|", "the record didn't name the exact voice");
  assert.equal(kept.heardMs, 1000);

  // A reload at 200%. The same paragraph and sentence cue held for nothing, and Resume drops
  // one second of words — five hundred milliseconds of the faster audio, whose whole paragraph
  // is now one second. Dropping the old thousand would have skipped the paragraph entire.
  let againHighlights = null;
  const again = reloadWith(store, messages, (p) => {
    p.session = page.session;
    againHighlights = armCloudResume(p);
  });
  await reopenedChannel(again);
  await again.settle();
  assert.equal(again.el("read-speed-box").value, "200%", "the premise: the reload didn't keep the new pace");
  assert.equal(again.el("read-aloud-label").text(), "Resume");
  assert.equal(again.el("read-steer-count").text(), "2 of 3");
  assert.equal(litSentence(againHighlights), "Bravo two is the sentence being heard.");
  assert.deepEqual(again.audioStreams, [], "the cue bought audio before Resume");
  await again.el("read-aloud").click();
  await again.settle();
  const resumed = again.audioStreams.at(-1);
  assert.equal(blockOf(resumed.url), "1");
  assert.ok(again.prepareCalls.some((asked) => asked.speed === 2),
    `nothing was prepared at the new pace: ${JSON.stringify(again.prepareCalls)}`);
  resumed.controller.bytes(joined(wavHeader(1000, 1), pcm(...new Array(1000).fill(0x2000))));
  await again.settle();
  resumed.controller.drop();
  await again.settle();
  const scheduled = [...again.audio.sources].filter((source) => source.buffer.getChannelData(0)[0] !== 0);
  assert.deepEqual(scheduled.map((source) => source.buffer.length), [500],
    "the resume dropped old-pace milliseconds into new-pace audio");

  // The same place in another cloud voice's mouth isn't a place at all. Playback is "audio"
  // either way, which is why the record names the voice and not only the route.
  for (const [why, voice] of [["a Wit.ai voice", "audio|wit|"], ["a chosen Wit.ai voice", "audio|wit|Ada"]]) {
    const copy = new Map(store);
    copy.set(key, JSON.stringify({ ...kept, voice }));
    const other = reloadWith(copy, messages, (p) => {
      p.session = new Map([[key, copy.get(key)]]);
      armCloudResume(p);
    });
    await reopenedChannel(other);
    await other.settle();
    assert.notEqual(other.el("read-aloud-label").text(), "Resume", `${why}: the place cued anyway`);
    assert.deepEqual(other.audioStreams, [], `${why}: something was asked for`);
  }
});

test("`#3505 reader-exact-resume`: Voice and another channel shelve the reader held, and a stale place never cues hours later", async () => {
  const messages = [message({ id: "1000000000000000001", channel_id: CHANNEL.id, content: RESUME_SENTENCES.join(" ") })];
  const elsewhere = [message({ id: "1000000000000000009", channel_id: OTHER_CHANNEL.id, content: "Build noise nobody read." })];
  const page = devicePage();
  page.channels = [{ ...CHANNEL }, { ...OTHER_CHANNEL }];
  serveByChannel(page, { [CHANNEL.id]: messages, [OTHER_CHANNEL.id]: elsewhere });
  await signIn(page);
  const rows = await inReadingMode(page, []);
  await rows[0].dispatch("click", {});
  await page.settle();
  page.deviceSpeech.utterances[0].end();
  await page.settle();
  page.deviceSpeech.utterances[1].end();
  await page.settle();
  assert.equal(page.deviceSpeech.utterances.at(-1).text, RESUME_SENTENCES[2],
    "the premise: the read isn't on its third sentence");

  // Voice: the sound goes, the place doesn't. Coming back cues it held, and Resume says the
  // exact sentence, as the document return does.
  await chooseMode(page, "voice");
  await page.settle();
  assert.equal(page.pure("readAloudOwner().nowPlaying"), null, "the message kept playing over the call");
  await chooseMode(page, "discord");
  await page.settle();
  assert.equal(page.el("read-aloud-label").text(), "Resume", "Voice lost the reader");
  assert.equal(page.deviceSpeech.utterances.length, 3, "the return spoke before Resume");
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(page.deviceSpeech.utterances.at(-1).text, RESUME_SENTENCES[2],
    "Resume after Voice didn't say the exact sentence");

  // Another channel: the read belonged to the one left, so nothing plays or cues here, and
  // coming back inside the sitting finds it held where it was.
  await readChannel(page, OTHER_CHANNEL.id);
  assert.equal(page.pure("readAloudOwner().nowPlaying"), null, "the read played on over another channel");
  assert.notEqual(page.el("read-aloud-label").text(), "Resume", "another channel cued this channel's reader");
  await readChannel(page, CHANNEL.id);
  // The channel's own read lands behind its saved rows; the reader cues when it does, rather
  // than from the cache, so an edit made meanwhile is the text it judges.
  await untilDeepLink(page, () => page.el("read-aloud-label").text() === "Resume");
  assert.equal(page.el("read-aloud-label").text(), "Resume", "coming back to the channel lost the reader");
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(page.deviceSpeech.utterances.at(-1).text, RESUME_SENTENCES[2]);

  // Hours later is another sitting. The same departure, with the clock taken past the
  // place's age while the other channel stands, cues nothing on the return — and the record
  // goes, so no later reading that lands can stand it up either.
  await readChannel(page, OTHER_CHANNEL.id);
  page.setClock(page.clock() + 2 * 60 * 60 * 1000 + 60_000);
  await readChannel(page, CHANNEL.id);
  await untilDeepLink(page, () => ![...page.storage.keys()].some((key) => String(key).includes("reader-place")));
  await page.settle();
  assert.notEqual(page.el("read-aloud-label").text(), "Resume", "a stale place cued hours later");
  assert.equal([...page.storage.keys()].some((key) => String(key).includes("reader-place")), false,
    "the stale record stayed for a later reading to cue");
});

test("`#3469` fold beside `#3505`: the real forget takes a shelved reader out of both storages, and the replacement can shelve its own", async () => {
  // A stop clears the kept place only where a message read is standing or
  // pending, and a shelved reader is precisely the read with nothing
  // standing. Its ids, digest and exact place therefore stood in memory and
  // in both storages after the credential went; the identity check kept the
  // replacement from cueing it, and latched the restore done in the process.
  const messages = [message({ id: "1000000000000000001", channel_id: CHANNEL.id, content: RESUME_SENTENCES.join(" ") })];
  const elsewhere = [message({ id: "1000000000000000009", channel_id: OTHER_CHANNEL.id, content: "Build noise nobody read." })];
  const page = devicePage();
  page.channels = [{ ...CHANNEL }, { ...OTHER_CHANNEL }];
  serveByChannel(page, { [CHANNEL.id]: messages, [OTHER_CHANNEL.id]: elsewhere });
  await signIn(page);
  const rows = await inReadingMode(page, []);
  await rows[0].dispatch("click", {});
  await page.settle();
  page.deviceSpeech.utterances[0].end();
  await page.settle();
  page.deviceSpeech.utterances[1].end();
  await page.settle();
  assert.equal(page.deviceSpeech.utterances.at(-1).text, RESUME_SENTENCES[2],
    "the premise: the read isn't on its third sentence");

  // Another channel shelves it held, with nothing playing or pending.
  await readChannel(page, OTHER_CHANNEL.id);
  assert.equal(page.pure("readAloudOwner().nowPlaying"), null,
    "fixture: a read is still standing, so an ordinary stop could clear its place");
  assert.equal(page.pure("readAloudOwner().pendingRead"), null);
  const places = () => [page.storage, page.session]
    .map((store) => [...store.keys()].filter((key) => String(key).includes("reader-place")));
  assert.ok(places().every((keys) => keys.length === 1),
    `fixture: the shelve didn't keep the place in both storages: ${JSON.stringify(places())}`);
  const spoken = page.deviceSpeech.utterances.length;

  // Another tab's replacement, through the page's one forget rather than the
  // speech owner called by hand.
  page.storage.set(TOKEN_STORAGE_KEY, "write-token-rrrrrrrrrrrrrrrr");
  await storageChanged(page);
  assert.deepStrictEqual(places(), [[], []],
    "the forget left the shelved reader in a storage");
  await recoverCredential(page);
  await readChannel(page, CHANNEL.id);
  await page.settle();
  assert.notEqual(page.el("read-aloud-label").text(), "Resume",
    "the old credential's shelved reader cued under the replacement");
  assert.equal(page.deviceSpeech.utterances.length, spoken, "the return spoke on its own");
  assert.deepStrictEqual(places(), [[], []],
    "a landing put the old reader's place back");

  // The latches went back with the place, so the replacement's own reader
  // shelves and cues on its own voice and channel reading rather than
  // inheriting a restore the old mismatch could have latched done.
  page.pure("setReadingMode(true)");
  await page.settle();
  await rowWithId(page, "1000000000000000001").dispatch("click", {});
  await page.settle();
  page.deviceSpeech.utterances.at(-1).end();
  await page.settle();
  assert.equal(page.deviceSpeech.utterances.at(-1).text, RESUME_SENTENCES[1],
    "fixture: the replacement's read isn't on its second sentence");
  await readChannel(page, OTHER_CHANNEL.id);
  await readChannel(page, CHANNEL.id);
  await untilDeepLink(page, () => page.el("read-aloud-label").text() === "Resume");
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(page.deviceSpeech.utterances.at(-1).text, RESUME_SENTENCES[1],
    "the replacement's own shelved reader didn't cue where it left off");
});

test("`#3505 reader-exact-resume`: Main and All keep the reader held, and an edited message cues at its start", async () => {
  const messages = [message({ id: "1000000000000000001", content: RESUME_SENTENCES.join(" ") })];
  const page = devicePage();
  page.threadingSupported = true;
  await signIn(page);
  const rows = await inReadingMode(page, messages);
  await rows[0].dispatch("click", {});
  await page.settle();
  page.deviceSpeech.utterances[0].end();
  await page.settle();
  assert.equal(page.deviceSpeech.utterances.at(-1).text, RESUME_SENTENCES[1], "the premise: not the second sentence");
  // A thread drill-in still carries a read playing; a switch between Main and All shelves it
  // held, because the reader changed what they're looking at and didn't ask for sound over it.
  await pickThread(page, page.el("thread-select").value === "main" ? "flat" : "main");
  await page.settle();
  assert.equal(page.el("read-aloud-label").text(), "Resume", "the view switch ended the reader");
  assert.equal(page.deviceSpeech.utterances.length, 2, "the switch spoke before Resume");
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(page.deviceSpeech.utterances.at(-1).text, RESUME_SENTENCES[1],
    "Resume after the view switch didn't say the exact sentence");

  // The message is edited while the page is away: its old chunk names other words now, so
  // the reader cues at the start, rather than landing nowhere in particular.
  const store = new Map();
  const before = await deviceReadAt(store, 2, messages);
  const edited = [message({ id: "1000000000000000001",
    content: "A rewritten opening sentence replaces the whole note. " + RESUME_SENTENCES.slice(1).join(" ") })];
  const again = deviceReload(before, store, edited);
  await reopenedChannel(again);
  await again.settle();
  assert.equal(again.el("read-aloud-label").text(), "Resume", "an edit lost the reader outright");
  await again.el("read-aloud").click();
  await again.settle();
  assert.match(again.deviceSpeech.utterances.at(-1).text, /rewritten opening sentence/,
    "the edited message resumed by a stale chunk");
});

test("`#3505 reader-exact-resume`: a cue whose preparation fails still buys no audio until Resume", async () => {
  // The whole-message route has no blocks to cue by, and its blob is the vendor's work done in
  // one ask, so deferring only the streamed block would have left the dearest ask at the cue.
  const store = new Map();
  const messages = resumeMessages();
  const page = newPage(store);
  const highlights = armCloudResume(page);
  await cloudReadInBravo(page, messages, highlights);
  const again = reloadWith(store, messages, (p) => {
    p.session = page.session;
    armCloudResume(p);
    p.prepareFails = true;
  });
  await reopenedChannel(again);
  await again.settle();
  assert.equal(again.el("read-aloud-label").text(), "Resume", "a failed preparation lost the reader");
  assert.deepEqual(again.speakCalls, [], "the cue fetched the whole message before any gesture");
  assert.deepEqual(again.audioStreams, []);
  await again.el("read-aloud").click();
  await again.settle();
  assert.deepEqual(again.speakCalls, [BLOCKED_ID], "Resume didn't ask for the message");
  assert.equal(again.el("read-aloud-label").text(), "Pause");
});

test("`#3505 reader-exact-resume`: Settings, Help and sign-in shelve a device read, and the return cues it", async () => {
  // The screens that take a device read's sound away used to take its place with it: an
  // ordinary stop in `showScreen`, which the first delta's "however you leave it" never
  // reached. Each leg walks on a sentence, so a return that cued an older place fails too.
  const messages = [message({ id: "1000000000000000001", content: RESUME_SENTENCES.join(" ") })];
  const page = await deviceReadAt(new Map(), 2, messages);

  await page.el("open-settings").click();
  await page.settle();
  assert.equal(page.screen(), "settings", "the premise: Settings isn't up");
  assert.equal(page.pure("readAloudOwner().nowPlaying"), null, "the device read played over Settings");
  await page.el("close-settings").click();
  await page.settle();
  assert.equal(page.el("read-aloud-label").text(), "Resume", "Settings lost the reader");
  assert.equal(page.deviceSpeech.utterances.length, 3, "the return spoke before Resume");
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(page.deviceSpeech.utterances.at(-1).text, RESUME_SENTENCES[2],
    "Resume after Settings didn't say the exact sentence");
  page.deviceSpeech.utterances.at(-1).end();
  await page.settle();

  // Help from the list itself, not through Settings, so its own departure is what's judged.
  await press(page, page.el("scroll-area"), "?", { shiftKey: true });
  await page.settle();
  assert.equal(page.screen(), "help", "the premise: Help isn't up");
  assert.equal(page.pure("readAloudOwner().nowPlaying"), null, "the device read played over Help");
  await page.el("close-help").click();
  await page.settle();
  assert.equal(page.el("read-aloud-label").text(), "Resume", "Help lost the reader");
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(page.deviceSpeech.utterances.at(-1).text, RESUME_SENTENCES[3],
    "Resume after Help didn't say the sentence the read had reached by then");
  page.deviceSpeech.utterances.at(-1).end();
  await page.settle();

  // The sign-in screen shown over a standing read. Forgetting a token is a different act —
  // it clears the channel first, deliberately — and this is the screen change alone.
  page.pure("showScreen('signin')");
  await page.settle();
  assert.equal(page.pure("readAloudOwner().nowPlaying"), null, "the device read played over sign-in");
  page.pure("showScreen('main')");
  await page.settle();
  assert.equal(page.el("read-aloud-label").text(), "Resume", "sign-in lost the reader");
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(page.deviceSpeech.utterances.at(-1).text, RESUME_SENTENCES[4],
    "Resume after sign-in didn't say the exact sentence");
});

test("`#3505 reader-exact-resume`: a cloud read the device voice took over cues after a document link, and a thread carry keeps it", async () => {
  // Who spoke and what stood selected are different facts. The record used to name only the
  // device, so the cloud selection that was still standing wouldn't cue its chunks after a
  // document link, and a thread carry refused the capture without saving it anywhere.
  const key = "github:octo/widgets@main:docs/guide.md";
  const href = "https://github.com/octo/widgets/blob/main/docs/guide.md";
  const messages = [message({ id: "1000000000000000001", content: RESUME_SENTENCES.join(" "),
    content_html: `<p>${RESUME_SENTENCES.join(" ")} And <a href="${href}" data-doc="${key}" ` +
      `target="_blank" rel="noopener noreferrer nofollow">the guide</a> is linked from it.</p>\n` })];
  const page = newPage(new Map(), SCRIPT, (p) => p.enableHistory());
  page.enableStreamedAudio();
  page.enableDeviceSpeech();
  page.documents = [{ key, title: "The guide", content: "# The guide\n\nAll the words.\n", outline: ["The guide"] }];
  await signIn(page);
  const rows = await inReadingMode(page, messages);
  await rows[0].dispatch("click", {});
  await page.settle();
  // The cloud voice answers with silence (`#548`), and the reader takes the device voice.
  page.audioStreams[0].controller.bytes(joined(wavHeader(24000, 1), silentPcm(20400)));
  page.audioStreams[0].controller.drop();
  await page.settle();
  assert.equal(page.el("read-on-device").hidden, false, "the premise: the device voice wasn't offered");
  await page.el("read-on-device").click();
  await page.settle();
  page.deviceSpeech.utterances[0].end();
  await page.settle();
  page.deviceSpeech.utterances[1].end();
  await page.settle();
  assert.equal(page.deviceSpeech.utterances.at(-1).text, RESUME_SENTENCES[2],
    "the premise: the device read isn't on its third sentence");
  assert.equal(page.el("settings-audio-source").value, "agent",
    "the premise: Read with device voice changed the selection");
  const kept = JSON.parse([...page.storage.entries()].find(([name]) => String(name).includes("reader-place"))[1]);

  // The owner's accident on this read: the document link, then Back.
  const link = rowWithId(page, "1000000000000000001").descendants().find((node) => node.tagName === "a");
  const tap = { button: 0, prevented: false, preventDefault() { this.prevented = true; }, stopPropagation() {} };
  await link.dispatch("click", tap);
  await page.settle();
  await untilDeepLink(page, () => !page.el("docs-reader").hidden && page.el("doc-title").text().includes("The guide"));
  await page.browserBack();
  await untilDeepLink(page, () => !page.el("pane-discord").hidden && page.el("read-aloud-label").text() === "Resume");
  await page.settle();
  assert.equal(page.deviceSpeech.utterances.length, 3, "the return spoke before Resume");
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(page.deviceSpeech.utterances.at(-1).text, RESUME_SENTENCES[2],
    "Back didn't give the device reader its exact sentence back under the cloud selection");
  assert.deepEqual([kept.voice, kept.selectedVoice], ["browser|device|", "audio|agent|"],
    "the record didn't name both the voice that spoke and the selection it spoke under");
  page.deviceSpeech.utterances.at(-1).end();
  await page.settle();

  // A thread switch's own sequence — capture, stop, take up in the new view — carries the
  // device chunks playing, rather than refusing a voice the selection doesn't name.
  const snapshot = page.pure("readAloudOwner().readerSnapshot()");
  page.pure("readAloudOwner().stopReading()");
  assert.equal(page.pure(`readAloudOwner().resumeReader(${JSON.stringify(snapshot)})`), true,
    "the thread carry refused the device read it had captured");
  await page.settle();
  assert.equal(page.deviceSpeech.utterances.at(-1).text, RESUME_SENTENCES[3],
    "the carry didn't take the device read up at its exact sentence");
});

test("`#3505 reader-exact-resume`: changing a Wit.ai voice while a read plays keeps its capture, and choosing it back cues it", async () => {
  // A real catalogue, not a mutated record: Ada reads, Bryn is chosen in Settings while Ada
  // is still speaking, and a thread switch then captures a read the standing voice can't
  // take up. That refusal used to be the end of the place.
  const page = newPage(new Map());
  const highlights = armCloudResume(page);
  page.readAloud = { backend: "wit", label: "Wit.ai", playback: "audio", local_only: false,
    pacing: { min: 50, max: 200, step: 1, own_max: 200 } };
  page.witVoices = ["Ada", "Bryn"];
  const choose = async (name) => {
    const picker = page.el("settings-wit-voice");
    picker.value = name;
    await picker.dispatch("change");
    await page.settle();
    assert.equal(picker.value, name, `the premise: the picker isn't on ${name}`);
  };
  await cloudReadInBravo(page, resumeMessages(), highlights, 1, async (p) => {
    await p.settle();
    assert.equal(p.el("settings-wit-voice").disabled, false, "the premise: the catalogue didn't load");
    await choose("Ada");
  });
  assert.equal(litSentence(highlights), "Bravo two is the sentence being heard.",
    "the premise: Ada isn't mid-paragraph");

  await page.el("open-settings").click();
  await page.settle();
  assert.notEqual(page.pure("readAloudOwner().nowPlaying"), null,
    "the premise: a cloud read didn't play on over Settings");
  await choose("Bryn");
  await page.el("close-settings").click();
  await page.settle();
  assert.notEqual(page.pure("readAloudOwner().nowPlaying"), null,
    "choosing a voice for later reads stopped the read in progress");

  // The thread switch's sequence. Bryn can't take Ada's heard milliseconds up, and the
  // capture waits held instead of going with the stop.
  const snapshot = page.pure("readAloudOwner().readerSnapshot()");
  assert.equal(snapshot.voice, "audio|wit|Ada", "the capture didn't name the voice that spoke");
  page.pure("readAloudOwner().stopReading()");
  assert.equal(page.pure(`readAloudOwner().resumeReader(${JSON.stringify(snapshot)})`), false,
    "another catalogue voice took the place up anyway");
  const keptEntry = [...page.storage.entries()].find(([name]) => String(name).includes("reader-place"));
  assert.ok(keptEntry, "the refused carry discarded the capture outright");
  const kept = JSON.parse(keptEntry[1]);
  assert.deepEqual([kept.voice, kept.block, kept.heardMs, kept.paused], ["audio|wit|Ada", 1, 1000, true],
    "the refused carry discarded the exact place it had captured");
  assert.notEqual(page.el("read-aloud-label").text(), "Resume", "Bryn cued Ada's reader");

  // Choosing Ada back cues it on that act alone: no poll is run, and the label is read
  // before Settings closes, so neither a reading landing nor the return can take credit.
  await page.el("open-settings").click();
  await page.settle();
  await choose("Ada");
  assert.equal(page.el("read-aloud-label").text(), "Resume",
    "choosing the voice back didn't cue the waiting reader");
  await page.el("close-settings").click();
  await page.settle();
  assert.equal(page.el("read-steer-count").text(), "2 of 3", "the return cued another paragraph");
  assert.equal(litSentence(highlights), "Bravo two is the sentence being heard.");
  const streams = page.audioStreams.length;
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(page.audioStreams.length, streams + 1, "Resume didn't ask for exactly one block");
  assert.equal(blockOf(page.audioStreams.at(-1).url), "1", "Resume asked for another paragraph");
});

test("`#3505 reader-exact-resume`: toggling the voice source shelves a standing read, and toggling back cues it with no poll", async () => {
  const page = devicePage();
  page.readAloud = { backend: "conversation", label: "Internal voice preview", playback: "audio",
    local_only: false, pacing: { min: 50, max: 200, step: 1, own_max: 200 } };
  await signIn(page);
  const rows = await inReadingMode(page, [message({ id: "1000000000000000001", content: RESUME_SENTENCES.join(" ") })]);
  await page.el("audio-source").click();
  await page.settle();
  assert.equal(page.el("settings-audio-source").value, "device", "the premise: the device voice isn't selected");
  await rows[0].dispatch("click", {});
  await page.settle();
  page.deviceSpeech.utterances[0].end();
  await page.settle();
  page.deviceSpeech.utterances[1].end();
  await page.settle();
  assert.equal(page.deviceSpeech.utterances.at(-1).text, RESUME_SENTENCES[2], "the premise: not the third sentence");

  // Away while it speaks, then straight back. No channel reading runs between the presses,
  // which is the quiet channel's case: the toggle itself has to cue what it made possible.
  await page.el("audio-source").click();
  await page.settle();
  assert.equal(page.pure("readAloudOwner().nowPlaying"), null, "the device read played on under the cloud voice");
  assert.notEqual(page.el("read-aloud-label").text(), "Resume", "the cloud voice cued the device place");
  await page.el("audio-source").click();
  await page.settle();
  assert.equal(page.el("read-aloud-label").text(), "Resume", "toggling back left the reader waiting for a poll");
  assert.equal(page.deviceSpeech.utterances.length, 3, "the toggle spoke before Resume");
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(page.deviceSpeech.utterances.at(-1).text, RESUME_SENTENCES[2],
    "Resume after the toggle didn't say the exact sentence");
});

test("`#3505 reader-exact-resume`: an unchanged delta is a landed reading, and a waiting reader cues on it", async () => {
  // The no-draw refresh returned before the rows-landed signal, so a reader waiting for a
  // reading waited for the channel to change. Shelving on the channel itself is the one
  // waiting state no return or toggle has already answered, which is what isolates the poll.
  const messages = [message({ id: "1000000000000000001", content: RESUME_SENTENCES.join(" ") })];
  const page = devicePage();
  page.threadingSupported = true;
  page.messages = messages;
  page.threads = [];
  const server = forwardTimeline(page);
  await signIn(page);
  const rows = await inReadingMode(page, messages);
  await pollOnce(page);
  await rows[0].dispatch("click", {});
  await page.settle();
  page.deviceSpeech.utterances[0].end();
  await page.settle();
  page.deviceSpeech.utterances[1].end();
  await page.settle();
  assert.equal(page.deviceSpeech.utterances.at(-1).text, RESUME_SENTENCES[2], "the premise: not the third sentence");
  assert.equal(page.pure("readAloudOwner().shelveReader()"), true);
  await page.settle();
  assert.notEqual(page.el("read-aloud-label").text(), "Resume", "the premise: something cued the reader already");
  const reads = server.reads.length;
  const drawn = page.el("discord-log").children[0];
  await pollOnce(page);
  assert.ok(server.reads.length > reads && server.reads.at(-1).after !== null,
    `the premise: the poll wasn't a delta (${JSON.stringify(server.reads.slice(reads))})`);
  assert.equal(page.el("discord-log").children[0], drawn, "the premise: the unchanged delta redrew its rows");
  assert.equal(page.el("read-aloud-label").text(), "Resume", "a quiet channel left the waiting reader waiting");
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(page.deviceSpeech.utterances.at(-1).text, RESUME_SENTENCES[2]);
});

test("`#3505 reader-exact-resume`: an edit landing during playback isn't digested as words the voice said", async () => {
  // The place used to recompute its digest from the messages as drawn at every tick, so an
  // edit that landed mid-read replaced the digest along with the words and the return
  // resumed by the old chunk into the new text. The digest belongs to the read's start.
  const messages = [message({ id: "1000000000000000001", content: RESUME_SENTENCES.join(" ") })];
  const page = await deviceReadAt(new Map(), 2, messages);
  const rewritten = [
    "A rewritten opening sentence replaces the whole note entirely.",
    "The rewritten second sentence keeps another thought going on.",
    "The rewritten third sentence stands where the old one was heard.",
    "The rewritten fourth sentence records a different fallback tonight.",
  ];
  page.messages = [{ ...messages[0], content: rewritten.join(" ") }];
  await reReadChannel(page);
  assert.match(rowWithId(page, "1000000000000000001").text(), /rewritten opening/,
    "the premise: the edit didn't land during playback");
  assert.notEqual(page.pure("readAloudOwner().nowPlaying"), null,
    "the premise: the edit stopped the read it landed under");

  await chooseMode(page, "voice");
  await page.settle();
  await chooseMode(page, "discord");
  await page.settle();
  assert.equal(page.el("read-aloud-label").text(), "Resume", "the edit lost the reader outright");
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(page.deviceSpeech.utterances.at(-1).text, rewritten[0],
    "the return resumed by a chunk of the old words into the rewritten message");

  // And the restarted read is a read of the new words, not a place forever judged against
  // the old digest: its next departure keeps the sentence it had reached in them.
  page.deviceSpeech.utterances.at(-1).end();
  await page.settle();
  await chooseMode(page, "voice");
  await page.settle();
  await chooseMode(page, "discord");
  await page.settle();
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(page.deviceSpeech.utterances.at(-1).text, rewritten[1],
    "a later departure started the rewritten message over again");
});

test("`#3505 reader-exact-resume`: a later part deleted meanwhile restarts at the message that remains", async () => {
  // A deleted part digests as null, and null used to read as unedited — the one change the
  // digest most needed to catch was the one it excused.
  const store = new Map();
  const first = message({ id: "1000000000000000001", timestamp: "2026-08-19T14:00:00Z",
    content: RESUME_SENTENCES.slice(0, 3).join(" ") });
  const messages = [first, message({ id: "1000000000000000002", timestamp: "2026-08-19T14:00:01Z",
    content: RESUME_SENTENCES.slice(3).join(" ") })];
  const page = await deviceReadAt(store, 2, messages);
  const kept = JSON.parse([...store.entries()].find(([name]) => String(name).includes("reader-place"))[1]);
  assert.deepEqual(kept.parts, ["1000000000000000001", "1000000000000000002"],
    "the premise: the read didn't hold both parts of the combined row");

  const again = deviceReload(page, store, [first]);
  await reopenedChannel(again);
  await again.settle();
  assert.equal(again.el("read-aloud-label").text(), "Resume", "the deletion lost the reader outright");
  await again.el("read-aloud").click();
  await again.settle();
  assert.equal(again.deviceSpeech.utterances.at(-1).text, RESUME_SENTENCES[0],
    "the reload resumed by indexes into a row that no longer holds all its messages");
  assert.equal(again.el("error").textContent, "", "the deleted part was asked for anyway");
});

test("`#3505 reader-exact-resume`: a cue preparation couldn't cut into blocks resumes at the message's start", async () => {
  // Preparation fails at the cue and succeeds at Resume, which is where the old shape did
  // its damage: whole parts beside a paragraph's heard offset, so the jump took block null
  // plus that offset into the first paragraph. An unstreamed read reopens at its message.
  const store = new Map();
  const messages = resumeMessages();
  const page = newPage(store);
  const highlights = armCloudResume(page);
  await cloudReadInBravo(page, messages, highlights);
  const again = reloadWith(store, messages, (p) => {
    p.session = page.session;
    armCloudResume(p);
    p.prepareFails = true;
  });
  await reopenedChannel(again);
  await again.settle();
  assert.equal(again.el("read-aloud-label").text(), "Resume", "a failed preparation lost the reader");
  assert.deepEqual(again.audioStreams, [], "the cue bought audio before any gesture");
  assert.deepEqual(again.speakCalls, [], "the cue fetched the whole message before any gesture");

  again.prepareFails = false;
  await again.el("read-aloud").click();
  await again.settle();
  const resumed = again.audioStreams.at(-1);
  assert.ok(resumed, "Resume asked for no streamed block once preparation worked again");
  assert.equal(blockOf(resumed.url), "0", "Resume didn't start at the message's first paragraph");
  resumed.controller.bytes(joined(wavHeader(1000, 1), pcm(...new Array(2000).fill(0x2000))));
  await again.settle();
  resumed.controller.drop();
  await again.settle();
  const scheduled = [...again.audio.sources].filter((source) => source.buffer.getChannelData(0)[0] !== 0);
  assert.deepEqual(scheduled.map((source) => source.buffer.length), [2000],
    "Resume dropped the middle paragraph's heard time into the first paragraph");
});
