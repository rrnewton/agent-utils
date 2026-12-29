// `#2279 vibe-talk-post-facto-labels` (owner requests 380, 382): a label added to a message after
// the fact, from its ⋯ menu and the phone's long-press sheet. One label set: a menu-added `#perf`
// is the label a typed `#perf` makes; a plain name rides beside it. The fixture keeps the menu
// labels as the server does (tests/js/page/fixture.mjs, `labelRoute`), and the page's exact
// requests are asserted, not a stand-in call; the server route itself is proven through the real
// router in tests/message_labels.rs.

import assert from "node:assert/strict";

import { CSS_CODE, HTML_CODE, SCRIPT, backlog, channelReads, channelRow, chooseMode, focused, hold, message, nameTranscriptDay, newPage, openTranscriptDay, passTime, pickLabel, press, reReadChannel, rowMoreButton, showDiscord, signIn, storedPin, test, threadData, unfiltered } from "./fixture.mjs";

const labelItem = (li) => li.descendants().find((node) => node.className === "row-label-button");
const chipTexts = (li) => li.descendants().filter((node) => node.hasClass && node.hasClass("label-chip")).map((node) => node.textContent);
const pickerRows = (page) => page.el("label-picker-list").children;
const pickerRowNamed = (page, name) => pickerRows(page).find((li) => li.getAttribute("data-value") === name);

async function labelledPage({ threading = true, messages = null } = {}) {
  const page = newPage();
  page.threadingSupported = threading;
  page.serveLabelsRevision = true;
  await signIn(page);
  const held = messages || backlog(3);
  const rows = await showDiscord(page, held);
  return { page, rows, messages: held };
}

async function openPicker(page, row) {
  await rowMoreButton(row).click();
  await labelItem(row).click();
  await page.settle();
  await page.settle();
}

async function typeAndEnter(page, text) {
  await page.el("label-picker-input").setValue(text);
  await page.el("label-picker-input").dispatch("keydown", { key: "Enter", preventDefault: () => {} });
  await page.settle();
  await page.settle();
}

for (const threading of [true, false]) {
  test(`\`#2279\`: Add label… opens the picker, a new #name is added with the page's exact PUT, and the chip shows at once (threading ${threading})`, async () => {
    const { page, messages } = await labelledPage({ threading });
    const id = String(messages[1].id);
    await openPicker(page, channelRow(page, id));
    assert.equal(page.el("label-picker").hidden, false, "Add label… did not open the picker");
    assert.equal(pickerRows(page)[0].getAttribute("data-value"), "pinned", "Pinned is not the built-in first row");
    await typeAndEnter(page, "#Perf");
    const write = page.labelCalls.find((call) => call.method === "PUT");
    assert.ok(write, "no label write was sent");
    assert.equal(write.id, id, "the write named another message");
    assert.deepStrictEqual(write.body, { name: "#perf" }, "the write's body is not the page's exact request");
    assert.deepStrictEqual(chipTexts(channelRow(page, id)), ["#perf"], "the row does not show the added label");
    assert.equal(page.el("label-picker").hidden, false, "the picker closed after an add (it stays open for more)");
    assert.equal(page.el("label-picker-input").value, "", "the field kept the added name");
    // The label on the message, with its ×: the menu added it, so the menu may take it off.
    const current = page.el("label-picker-current").children;
    assert.equal(current.length, 1);
    const remove = current[0].descendants().find((node) => node.className === "label-picker-remove");
    assert.ok(remove, "a menu-added label has no ×");
    await remove.click();
    await page.settle();
    await page.settle();
    const removal = page.labelCalls.find((call) => call.method === "DELETE");
    assert.ok(removal, "× sent no removal");
    assert.deepStrictEqual(removal.body, { name: "#perf" });
    assert.deepStrictEqual(chipTexts(channelRow(page, id)), [], "the removed label still shows");
  });
}

test("`#2279`: a plain label goes on by name, its chip says no #, and the chip searches the explicit quoted form", async () => {
  const { page, messages } = await labelledPage();
  const id = String(messages[0].id);
  await openPicker(page, channelRow(page, id));
  await page.el("label-picker-input").setValue("Merge  Queue");
  const offered = pickerRows(page).find((li) => li.hasClass("label-picker-new"));
  assert.ok(offered, "no new name is offered");
  assert.equal(offered.children[1].textContent, "Add new label merge queue",
    "the new plain name is not offered as it will be kept");
  await typeAndEnter(page, "Merge  Queue");
  assert.deepStrictEqual(page.labelCalls.find((call) => call.method === "PUT").body, { name: "merge queue" });
  const chip = channelRow(page, id).descendants().find((node) => node.hasClass && node.hasClass("label-chip"));
  assert.equal(chip.textContent, "merge queue");
  assert.ok(chip.hasClass("label-chip-plain"));
  await page.el("label-picker-close").click();
  await page.settle();
  await chip.dispatch("click", { stopPropagation: () => {} });
  await page.settle();
  assert.equal(page.el("search-field").value, 'label:"merge queue"', "a plain chip searched the bare form");
  assert.deepStrictEqual(unfiltered(page, "discord-log").map((li) => li.getAttribute("data-id")), [id]);
});

test("`#2279`: a label the message text carries has no × and the picker says why it stays", async () => {
  const messages = backlog(2);
  messages[0].labels = ["kvm"];
  const { page } = await labelledPage({ messages });
  const id = String(messages[0].id);
  await openPicker(page, channelRow(page, id));
  const current = page.el("label-picker-current").children;
  assert.equal(current.length, 1);
  assert.equal(current[0].descendants().find((node) => node.className === "label-picker-remove"), undefined,
    "a text-derived label offers ×");
  assert.match(page.el("label-picker-note").textContent, /#kvm is in the message text, so it stays/);
  // Tapping its ✓ row says the same, and sends nothing.
  await pickerRowNamed(page, "#kvm").click();
  await page.settle();
  assert.equal(page.labelCalls.filter((call) => call.method !== "GET").length, 0, "a text label was written");
  assert.match(page.el("label-picker-note").textContent, /stays while the text has it/);
});

test("`#2301 vibe-talk-ui-review-findings-11-26`: the picker's field says Find or add, the # syntax is its own hint, and each count says what it counts", async () => {
  const messages = backlog(3);
  messages[0].labels = ["kvm"];
  messages[2].labels = ["kvm"];
  const { page } = await labelledPage({ messages });
  await openPicker(page, channelRow(page, String(messages[1].id)));
  // The markup's half (this fixture builds no attributes from it): the field and its hint.
  const field = /<input id="label-picker-input"([^>]*)>/.exec(HTML_CODE);
  assert.ok(field, "the picker's field is gone from web/voice.html");
  assert.match(field[1], /\splaceholder="Find or add"/, "the placeholder still carries prose");
  assert.match(field[1], /\saria-describedby="label-picker-hint"/, "the field is not described by its hint");
  const hint = /<p id="label-picker-hint"([^>]*)>([^<]*)<\/p>/.exec(HTML_CODE);
  assert.ok(hint, "the # hint is not in the picker's markup");
  assert.doesNotMatch(hint[1], /\shidden\b/, "the # hint is hidden until typing");
  assert.match(hint[2], /#.*hashtag label/, "the hint does not say what # does");
  assert.equal(page.el("label-picker-hint").hidden, false, "the # hint is not up without typing");
  // `R5`/`R8`: Pinned in the rows' own ink, and the chip's × at the sheet's weight.
  assert.doesNotMatch(CSS_CODE, /\.label-picker-pinned \.label-picker-name\s*\{[^}]*--pin-ink/, "Pinned is still gold");
  assert.match(CSS_CODE, /\.label-picker-remove\s*\{[^}]*font-weight:\s*400/, "the chip's × is not drawn at the plain weight");
  const kvm = pickerRowNamed(page, "#kvm");
  assert.ok(kvm, "the loaded history's #kvm is not offered");
  const count = kvm.children.find((node) => node.className === "label-picker-count");
  assert.equal(count.textContent, "2 in loaded history", "the row's count is bare");
  assert.equal(pickerRows(page)[0].getAttribute("data-value"), "pinned", "Pinned is still the first row");
  assert.equal(pickerRows(page)[0].children.find((node) => node.className === "label-picker-count"), undefined,
    "Pinned grew a count");
});

test("`#2279`: the picker's Pinned row toggles the message's pin, pin and labels in one place", async () => {
  const { page, messages } = await labelledPage();
  const id = String(messages[2].id);
  await openPicker(page, channelRow(page, id));
  await pickerRowNamed(page, "pinned").click();
  await page.settle();
  await page.settle();
  const pinWrite = page.pinCalls.find((call) => call.method === "PUT");
  assert.ok(pinWrite, "the Pinned row did not pin");
  assert.equal(String(pinWrite.id), id);
});

test("`#2279`: another device's label arrives as a `labels` event and shows with no reload", async () => {
  const { page, messages } = await labelledPage();
  const id = String(messages[1].id);
  const reads = channelReads(page).length;
  page.stream().push(`event: labels\ndata: ${JSON.stringify({
    channel_id: page.channels[0].id, message_id: id, labels: ["kvm"], plain_labels: ["merge queue"],
    manual_labels: ["#kvm", "merge queue"], derived: true, revision: 7,
  })}\n\n`);
  await page.settle();
  await page.settle();
  assert.deepStrictEqual(chipTexts(channelRow(page, id)), ["#kvm", "merge queue"], "the event's labels are not on the row");
  assert.equal(channelReads(page).length, reads, "the event cost a channel re-read");
  // An older state for the same message changes nothing.
  page.stream().push(`event: labels\ndata: ${JSON.stringify({
    channel_id: page.channels[0].id, message_id: id, labels: [], plain_labels: [], manual_labels: [],
    derived: true, revision: 6,
  })}\n\n`);
  await page.settle();
  assert.deepStrictEqual(chipTexts(channelRow(page, id)), ["#kvm", "merge queue"], "a stale event undid a newer one");
});

test("`#2279`: a label added or removed while the page missed the event is caught up by the next read's revision", async () => {
  const { page, messages } = await labelledPage();
  const id = String(messages[0].id);
  // Another device labels the message while this page is not listening: only the server knows.
  page.menuLabels.set(id, ["#later"]);
  page.labelsRevision = 4;
  page.messages = page.messages.map((m) => (String(m.id) === id ? { ...m, labels: ["later"], manual_labels: ["#later"] } : m));
  await reReadChannel(page);
  await page.settle();
  assert.ok(page.labelCalls.some((call) => call.method === "GET"), "the moved revision did not read the channel's list");
  assert.deepStrictEqual(chipTexts(channelRow(page, id)), ["#later"], "the missed label did not show");
  // ...and taken off again elsewhere: the complete list no longer names it, so it goes.
  page.menuLabels.set(id, []);
  page.labelsRevision = 5;
  page.messages = page.messages.map((m) => {
    if (String(m.id) !== id) return m;
    const next = { ...m };
    delete next.labels;
    delete next.manual_labels;
    return next;
  });
  await reReadChannel(page);
  await page.settle();
  assert.deepStrictEqual(chipTexts(channelRow(page, id)), [], "a label removed elsewhere still shows");
});

test("`#2279`: the phone's long-press sheet offers Label…, which opens the same picker", async () => {
  const { page, messages } = await labelledPage({ messages: [message({ id: "300", content: "hold me" })] });
  const row = channelRow(page, "300");
  await hold(page, row);
  const sheet = row.descendants().find((node) => node.className === "msg-details");
  assert.ok(sheet, "the long press did not open the details sheet");
  const label = sheet.descendants().find((node) => node.hasClass && node.hasClass("msg-details-label"));
  assert.ok(label, "the details sheet has no Label…");
  assert.equal(label.textContent, "Label…");
  await label.click();
  await page.settle();
  assert.equal(page.el("label-picker").hidden, false, "Label… did not open the picker");
  assert.equal(page.el("label-picker-input").getAttribute("aria-disabled"), "false", "online, the field looked inactive");
  void messages;
});

test("`#2279`: offline, the picker writes nothing and says so, as Pin does", async () => {
  const { page, messages } = await labelledPage();
  const id = String(messages[0].id);
  // `#2730`: the browser's offline word alone says nothing — the picker opens as usual.
  await page.setOnline(false);
  await openPicker(page, channelRow(page, id));
  assert.equal(page.el("label-picker-note").textContent, "",
    "the browser's offline word alone showed the picker as offline");
  await page.setOnline(true);
  // A real failure is what makes the page offline: a write that never arrives.
  page.networkDown = true;
  await typeAndEnter(page, "#perf");
  await page.settle();
  assert.match(page.el("label-picker-note").textContent, /^Could not reach vibe-talk/,
    "a real failure was not shown as one");
  await typeAndEnter(page, "#perf");
  assert.equal(page.el("label-picker-note").textContent, "Offline — nothing was added. Try again once the connection is back.");
  assert.equal(page.labelCalls.filter((call) => call.method !== "GET").length, 0, "a label was sent while offline");
  assert.deepStrictEqual(chipTexts(channelRow(page, id)), [], "an offline label was shown as made");
  page.networkDown = false;
  await page.settle();
  assert.equal(page.labelCalls.filter((call) => call.method !== "GET").length, 0, "the offline label was queued and sent later");
});

test("`#3359 vibe-talk-mode-popup`: a Settings label jumps to the filtered channel from Documents, Voice and Transcripts, and stays put over sign-in", async () => {
  // A click, which is why this survived a thorough keyboard suite: the
  // callback showed the main screen and filtered, so Documents got the
  // channel's hidden bar with `data-searching` set behind it, Voice
  // stood under a channel-label query, and Transcripts went on covering
  // the filtered list. The reader chose a label outright, so refusal
  // isn't the answer the keys got — the channel is entered whole, and
  // only then filtered.
  const labelButton = (page) => page.el("labels-list").children
    .flatMap((li) => li.children).find((node) => node.className === "label-name" && node.textContent === "#kvm");
  const openSettings = async (page) => {
    await press(page, page.el("scroll-area"), ",", { ctrlKey: true });
    await page.settle();
    await page.settle();
    assert.equal(page.screen(), "settings", "fixture: Ctrl+, didn't open Settings");
    assert.ok(labelButton(page), "fixture: Settings drew no #kvm label");
  };
  const filtered = (page, what) => {
    assert.equal(page.screen(), "main", `${what}: the label didn't leave Settings`);
    assert.equal(page.tab(), "discord", `${what}: the label filtered behind another view`);
    assert.equal(page.el("transcripts-view").hidden, true, `${what}: Transcripts still covers the filtered list`);
    assert.equal(page.el("search-field").hidden, false, `${what}: the search bar didn't open`);
    assert.equal(page.el("search-field").value, "label:#kvm", `${what}: the bar doesn't hold the label query`);
    assert.notEqual(page.el("screen-main").getAttribute("data-searching"), null, `${what}: the screen isn't marked as searching`);
    assert.equal(focused(page), page.el("search-field"), `${what}: the search field doesn't hold the keys`);
  };
  const backlogPage = async () => {
    const page = newPage();
    const messages = backlog(3);
    messages[0].labels = ["kvm"];
    messages[1].labels = ["kvm", "perf"];
    page.documents = [{ key: "field-notes", title: "Field notes",
      content: "# Field notes\n\nAlpha.\n\n## Results\n\nBeta.\n", outline: ["Field notes", "Results"] }];
    nameTranscriptDay(page);
    await signIn(page);
    await showDiscord(page, messages);
    return { page, messages };
  };

  // Documents, in the reader, with the entry read the channel's entry
  // owes counted: entering through the selector is the whole point, and
  // a filter applied before that read landed would be the read's to lose.
  {
    const { page, messages } = await backlogPage();
    await chooseMode(page, "docs");
    await page.settle();
    let card;
    for (let tries = 0; tries < 10 && !card; tries += 1) {
      await page.settle();
      card = page.el("documents-list").querySelectorAll(".doc-card")[0];
    }
    assert.ok(card, "fixture: no document card was drawn");
    await card.click();
    await page.settle();
    assert.equal(page.el("docs-reader").hidden, false, "fixture: the reader didn't open");
    await openSettings(page);
    const enters = () => page.requests.filter((one) => one.includes("reason=enter")).length;
    const before = enters();
    await labelButton(page).click();
    await page.settle();
    await page.settle();
    filtered(page, "Documents");
    assert.equal(enters(), before + 1, "Documents: the label entered the channel without its entry read");
    assert.deepStrictEqual(unfiltered(page, "discord-log").map((li) => li.getAttribute("data-id")),
      [String(messages[0].id), String(messages[1].id)], "Documents: the entry read lost the label filter");
  }

  // Voice and the plain channel beside it: the same jump, and a channel
  // already up keeps the filter its re-entry reads over.
  for (const mode of ["voice", "discord"]) {
    const { page, messages } = await backlogPage();
    if (mode !== "discord") {
      await chooseMode(page, mode);
      await page.settle();
    }
    await openSettings(page);
    await labelButton(page).click();
    await page.settle();
    await page.settle();
    filtered(page, mode);
    assert.deepStrictEqual(unfiltered(page, "discord-log").map((li) => li.getAttribute("data-id")),
      [String(messages[0].id), String(messages[1].id)], `${mode}: the list isn't filtered to the label`);
  }

  // A tall channel already up, read part way up it. Re-entering the pane
  // standing isn't an entry at all: `showView` captures no place for a
  // same-view call and still acts on what an earlier departure left, so
  // the label used to scroll to the newest line — or to a stale place,
  // where the reader had left and come back — before the filter ever got
  // to keep where they were. Every message carries the label here, so
  // the filter itself moves nothing and any move is the jump's.
  for (const left of [false, true]) {
    const what = left ? "a channel left and come back to" : "a channel never left";
    const page = newPage();
    nameTranscriptDay(page);
    await signIn(page);
    await showDiscord(page, Array.from({ length: 40 }, (_unused, i) =>
      message({ id: String(i + 1), content: `note ${i}`, labels: ["kvm"] })));
    const area = page.el("scroll-area");
    assert.ok(area.scrollHeight > area.clientHeight * 2, "the fixture list does not overflow, so this proves nothing");
    if (left) {
      area.scrollTop = 0;
      await chooseMode(page, "voice");
      await page.settle();
      await chooseMode(page, "discord");
      await page.settle();
      await page.settle();
    }
    area.scrollTop = Math.round((area.scrollHeight - area.clientHeight) / 2);
    await page.settle();
    const parked = area.scrollTop;
    const anchor = page.el("discord-log").children.find((li) => li.getBoundingClientRect().bottom > area.getBoundingClientRect().top);
    const anchorTop = anchor.getBoundingClientRect().top;
    const enters = () => page.requests.filter((one) => one.includes("reason=enter")).length;
    const before = enters();
    await openSettings(page);
    await labelButton(page).click();
    await page.settle();
    await page.settle();
    filtered(page, what);
    assert.ok(Math.abs(area.scrollTop - parked) <= 2,
      `${what}: the label moved the reader from ${parked} to ${area.scrollTop}`);
    assert.ok(Math.abs(anchor.getBoundingClientRect().top - anchorTop) <= 2,
      `${what}: the row under the reader's eye moved`);
    assert.equal(enters(), before, `${what}: the label re-read a channel whose poll never stopped`);
  }

  // A tall day scrolled away from where the channel stood (`#3359`
  // review). Transcripts shares #scroll-area with the lists it covers,
  // and closing it used to keep whatever offset the day left there —
  // the label and Channel in the popup alike preserved the day, not
  // the reader. The fixture tree nests the view in the scroller now,
  // as the markup does, so the day really is tall in it. Every message
  // carries the label, as above, so the filter can't explain a move;
  // the channel was left and come back to first, so a stale place
  // exists for a same-pane entry to act on as well.
  for (const way of ["popup", "label"]) {
    const what = `a tall day, left by ${way === "popup" ? "Channel in the popup" : "a Settings label"}`;
    const page = newPage(new Map(), SCRIPT, (p) => p.enableHistory({}));
    nameTranscriptDay(page);
    page.transcriptChunks = Array.from({ length: 30 }, (_unused, i) => ({
      id: `c${i}`, timestamp: "2026-11-15T12:00:00Z",
      content: `chunk ${i} of a long day, with enough words in it to take a line or two`,
      author: "coordx" }));
    await signIn(page);
    await showDiscord(page, Array.from({ length: 40 }, (_unused, i) =>
      message({ id: String(i + 1), content: `note ${i}`, labels: ["kvm"] })));
    const area = page.el("scroll-area");
    area.scrollTop = 0;
    await chooseMode(page, "voice");
    await page.settle();
    await chooseMode(page, "discord");
    await page.settle();
    await page.settle();
    area.scrollTop = Math.round((area.scrollHeight - area.clientHeight) / 2);
    await page.settle();
    const parked = area.scrollTop;
    const anchor = page.el("discord-log").children.find((li) => li.getBoundingClientRect().bottom > area.getBoundingClientRect().top);
    const anchorTop = anchor.getBoundingClientRect().top;
    const enters = () => page.requests.filter((one) => one.includes("reason=enter")).length;
    const before = enters();
    await chooseMode(page, "transcripts");
    await page.settle();
    await openTranscriptDay(page);
    assert.ok(area.scrollHeight > area.clientHeight * 2,
      `${what}: the day does not overflow the scroller, so this proves nothing`);
    // The day opens at its newest chunk; a page up is the reader's own
    // scroll in the shared scroller, which is exactly the input a
    // plain capture/restore mark would refuse to undo.
    await press(page, area, "PageUp");
    await page.settle();
    assert.ok(Math.abs(area.scrollTop - parked) > 100,
      `${what}: the day stands where the channel did (${area.scrollTop} vs ${parked}), so this proves nothing`);
    if (way === "popup") {
      await chooseMode(page, "discord");
    } else {
      await openSettings(page);
      await labelButton(page).click();
    }
    await page.settle();
    await page.settle();
    if (way === "label") filtered(page, what);
    else assert.equal(page.el("transcripts-view").hidden, true, `${what}: Transcripts still covers the channel`);
    assert.ok(Math.abs(area.scrollTop - parked) <= 2,
      `${what}: the reader came back at ${area.scrollTop}, the day's offset, not ${parked}`);
    assert.ok(Math.abs(anchor.getBoundingClientRect().top - anchorTop) <= 2,
      `${what}: the row under the reader's eye moved`);
    assert.equal(enters(), before, `${what}: the channel was re-read, though its poll never stopped`);
    // The deferred search pass the label defers holds the same place.
    await passTime(page, 1000);
    assert.ok(Math.abs(area.scrollTop - parked) <= 2,
      `${what}: a later pass moved the reader from ${parked} to ${area.scrollTop}`);
  }

  // A fling still standing when the label is pressed (`#3359` review).
  // Ordinary corrections wait for momentum, and this restore used to
  // queue behind it too, so the label's filter read the day's offset
  // and the queued delta landed on whatever the filter made of it.
  // The reader's own way back takes the scroll over instead, as a
  // deliberate jump does; the fixture runs no frames and hears no
  // `scrollend` until the test sends one, so the gesture really is
  // still standing at the press.
  {
    const what = "a tall day left mid-fling";
    const page = newPage(new Map(), SCRIPT, (p) => p.enableHistory({}));
    nameTranscriptDay(page);
    page.transcriptChunks = Array.from({ length: 30 }, (_unused, i) => ({
      id: `c${i}`, timestamp: "2026-11-15T12:00:00Z",
      content: `chunk ${i} of a long day, with enough words in it to take a line or two`,
      author: "coordx" }));
    await signIn(page);
    await showDiscord(page, Array.from({ length: 40 }, (_unused, i) =>
      message({ id: String(i + 1), content: `note ${i}`, labels: ["kvm"] })));
    const area = page.el("scroll-area");
    area.scrollTop = Math.round((area.scrollHeight - area.clientHeight) / 2);
    await page.settle();
    const parked = area.scrollTop;
    const anchorRow = page.el("discord-log").children.find((li) => li.getBoundingClientRect().bottom > area.getBoundingClientRect().top);
    const anchorTop = anchorRow.getBoundingClientRect().top;
    await chooseMode(page, "transcripts");
    await page.settle();
    await openTranscriptDay(page);
    await area.dispatch("wheel", { deltaY: -300 });
    area.scrollTop -= 300;
    await area.dispatch("scroll");
    assert.ok(Math.abs(area.scrollTop - parked) > 100,
      `${what}: the flung day stands where the channel did, so this proves nothing`);
    await openSettings(page);
    await labelButton(page).click();
    await page.settle();
    await page.settle();
    filtered(page, what);
    assert.ok(Math.abs(area.scrollTop - parked) <= 2,
      `${what}: the filter read ${area.scrollTop}, the fling's offset, not ${parked}`);
    assert.ok(Math.abs(anchorRow.getBoundingClientRect().top - anchorTop) <= 2,
      `${what}: the row under the reader's eye moved`);
    await page.documentEvent("scrollend", { target: area });
    await passTime(page, 1000);
    assert.ok(Math.abs(area.scrollTop - parked) <= 2,
      `${what}: something queued through the fling landed after the filter, at ${area.scrollTop}`);
  }

  // The layout moves under the day (`#3359` review). Ctrl+\\ still works
  // under Transcripts and puts Main on the left, while the place read
  // for that change measures a hidden list and sees no rows. A mark
  // taken on a thread reply in All then names a row Main doesn't draw,
  // and closing used to leave the day's offset standing after all.
  // The mark stays primary where it stands; only a missing one falls
  // through, first to a row that was in sight and Main also draws —
  // the row below the anchor is another reply here, so the common row
  // is what answers — and with replies filling the screen, to the
  // offset the reader left, clamped to the list now standing.
  for (const [target, after, way] of [["505", 20, "label"], ["501", 2, "popup"]]) {
    const what = target === "505" ? "All's replies over a root in sight, two columns under the day"
      : "replies filling the screen, two columns under the day";
    const page = newPage(new Map(), SCRIPT, (p) => p.enableHistory({}));
    nameTranscriptDay(page);
    page.transcriptChunks = Array.from({ length: 30 }, (_unused, i) => ({
      id: `c${i}`, timestamp: "2026-11-15T12:00:00Z",
      content: `chunk ${i} of a long day, with enough words in it to take a line or two`,
      author: "coordx" }));
    const record = { id: "spaces/A/threads/t1", root_message_id: "500", is_root: true,
      reply_count: 6, reply_count_exact: true };
    const messages = [];
    for (let i = 0; i < 15; i += 1) messages.push(message({ id: String(100 + i), content: `plain before ${i}`, labels: ["kvm"] }));
    const root = message({ id: "500", content: "thread root", thread: record, labels: ["kvm"] });
    messages.push(root);
    for (let i = 0; i < 6; i += 1) {
      messages.push(message({ id: String(501 + i), content: `thread answer ${i}`,
        thread: { ...record, is_root: false }, labels: ["kvm"] }));
    }
    for (let i = 0; i < after; i += 1) messages.push(message({ id: String(600 + i), content: `plain after ${i}`, labels: ["kvm"] }));
    page.threadingSupported = true;
    page.threads = [{ id: record.id, root, title: "T", reply_count: 6,
      reply_count_exact: true, updated_at: messages[21].timestamp }];
    await signIn(page);
    await showDiscord(page, messages);
    assert.equal(page.el("thread-select").value, "flat", `fixture: ${what} didn't open in All`);
    const area = page.el("scroll-area");
    const rowOf = (id) => page.el("discord-log").children.find((li) => li.getAttribute("data-id") === id);
    area.scrollTop += rowOf(target).getBoundingClientRect().top - area.getBoundingClientRect().top;
    await page.settle();
    const parked = area.scrollTop;
    const seen = page.el("discord-log").children
      .filter((li) => li.getBoundingClientRect().bottom > area.getBoundingClientRect().top
        && li.getBoundingClientRect().top < area.getBoundingClientRect().top + area.clientHeight)
      .map((li) => li.getAttribute("data-id"));
    assert.deepStrictEqual(seen, target === "505" ? ["505", "506", "600"] : ["501", "502", "503"],
      `fixture: ${what} doesn't park the reader where this case needs them`);
    const commonTop = target === "505" ? rowOf("600").getBoundingClientRect().top : null;
    await chooseMode(page, "transcripts");
    await page.settle();
    await openTranscriptDay(page);
    const dayTop = area.scrollTop;
    assert.ok(Math.abs(dayTop - parked) > 100, `${what}: the day stands where All did, so this proves nothing`);
    page.wideDesk = true;
    await press(page, area, "\\", { ctrlKey: true });
    await page.settle();
    await page.settle();
    assert.equal(page.el("screen-main").getAttribute("data-columns"), "two",
      `fixture: Ctrl+\\ under the day didn't give two columns`);
    assert.equal(page.el("transcripts-view").hidden, false, "fixture: the layout chord closed Transcripts");
    assert.ok(!rowOf(target), `fixture: Main draws ${target}, so the anchor isn't missing`);
    if (way === "label") {
      await openSettings(page);
      await labelButton(page).click();
    } else {
      await chooseMode(page, "discord");
    }
    await page.settle();
    await page.settle();
    if (way === "label") filtered(page, what);
    assert.notEqual(area.scrollTop, dayTop, `${what}: closing left the day's offset standing`);
    if (commonTop !== null) {
      assert.ok(Math.abs(rowOf("600").getBoundingClientRect().top - commonTop) <= 2,
        `${what}: the first row both lists show came back at ${rowOf("600").getBoundingClientRect().top}, not ${commonTop}`);
    } else {
      // All was taller than Main is, so the offset the reader left
      // isn't one Main can stand at: its foot is the clamped answer.
      assert.ok(parked > area.scrollHeight - area.clientHeight,
        `fixture: ${what} doesn't engage the clamp`);
      assert.equal(area.scrollTop, area.scrollHeight - area.clientHeight,
        `${what}: no row in common didn't give the clamped offset`);
    }
    const closed = area.scrollTop;
    await passTime(page, 1000);
    assert.equal(area.scrollTop, closed, `${what}: a later pass moved the reader`);
  }

  // Pinned over All is the same shape in the scroll fix (`#3359`
  // review). The place the layout switches keep names no rows in the
  // pins, rightly, so a reader parked on a pinned thread reply was
  // captured with nothing in sight: Ctrl+\ under the day put Main on
  // the left with the pins off, the anchor and the row below it stood
  // boxless in the hidden pinned list, and closing gave the clamped
  // Pinned offset rather than the row both lists show. Transcripts
  // captures the list it actually covers now, without widening the
  // place the layout switches read.
  {
    const what = "Pinned's replies over a row Main draws, two columns under the day";
    const page = newPage(new Map(), SCRIPT, (p) => p.enableHistory({}));
    nameTranscriptDay(page);
    page.transcriptChunks = Array.from({ length: 30 }, (_unused, i) => ({
      id: `c${i}`, timestamp: "2026-11-15T12:00:00Z",
      content: `chunk ${i} of a long day, with enough words in it to take a line or two`,
      author: "coordx" }));
    const record = { id: "spaces/A/threads/t1", root_message_id: "500", is_root: true,
      reply_count: 6, reply_count_exact: true };
    const messages = [];
    for (let i = 0; i < 15; i += 1) messages.push(message({ id: String(100 + i), content: `plain before ${i}`, labels: ["kvm"] }));
    const root = message({ id: "500", content: "thread root", thread: record, labels: ["kvm"] });
    messages.push(root);
    for (let i = 0; i < 6; i += 1) {
      messages.push(message({ id: String(501 + i), content: `thread answer ${i}`,
        thread: { ...record, is_root: false }, labels: ["kvm"] }));
    }
    for (let i = 0; i < 20; i += 1) messages.push(message({ id: String(600 + i), content: `plain after ${i}`, labels: ["kvm"] }));
    for (const m of messages) page.pinned.set(m.id, storedPin(m));
    page.servePinsRevision = true;
    page.pinsRevision = 3;
    page.threadingSupported = true;
    page.threads = [{ id: record.id, root, title: "T", reply_count: 6,
      reply_count_exact: true, updated_at: messages[21].timestamp }];
    await signIn(page);
    await showDiscord(page, messages);
    await pickLabel(page, "pinned");
    await page.settle();
    assert.equal(page.el("pane-discord").hasAttribute("data-pinned-only"), true, `fixture: ${what} hasn't got Pinned up`);
    const area = page.el("scroll-area");
    const rowOf = (id, list = "pinned-log") => page.el(list).children.find((li) => li.getAttribute("data-id") === id);
    area.scrollTop += rowOf("505").getBoundingClientRect().top - area.getBoundingClientRect().top;
    await page.settle();
    const parked = area.scrollTop;
    const seen = page.el("pinned-log").children
      .filter((li) => li.getBoundingClientRect().bottom > area.getBoundingClientRect().top
        && li.getBoundingClientRect().top < area.getBoundingClientRect().top + area.clientHeight)
      .map((li) => li.getAttribute("data-id"));
    assert.deepStrictEqual(seen, ["505", "506", "600"],
      `fixture: ${what} doesn't park the reader where this case needs them`);
    const commonTop = rowOf("600").getBoundingClientRect().top;
    await chooseMode(page, "transcripts");
    await page.settle();
    await openTranscriptDay(page);
    const dayTop = area.scrollTop;
    assert.ok(Math.abs(dayTop - parked) > 100, `${what}: the day stands where Pinned did, so this proves nothing`);
    page.wideDesk = true;
    await press(page, area, "\\", { ctrlKey: true });
    await page.settle();
    await page.settle();
    assert.equal(page.el("screen-main").getAttribute("data-columns"), "two",
      `fixture: Ctrl+\\ under the day didn't give two columns`);
    assert.equal(page.el("pane-discord").hasAttribute("data-pinned-only"), false,
      "fixture: Main kept the pins, so the anchor still stands");
    assert.ok(!rowOf("505", "discord-log"), "fixture: Main draws 505, so the anchor isn't missing");
    await chooseMode(page, "discord");
    await page.settle();
    await page.settle();
    assert.notEqual(area.scrollTop, dayTop, `${what}: closing left the day's offset standing`);
    assert.notEqual(area.scrollTop, parked, `${what}: closing gave the clamped Pinned offset`);
    assert.ok(Math.abs(rowOf("600", "discord-log").getBoundingClientRect().top - commonTop) <= 2,
      `${what}: the first pinned row Main also draws came back at ${rowOf("600", "discord-log").getBoundingClientRect().top}, not ${commonTop}`);
    const closed = area.scrollTop;
    await passTime(page, 1000);
    assert.equal(area.scrollTop, closed, `${what}: a later pass moved the reader`);
  }

  // Transcripts over the thread list, the layout the view covers whole:
  // the jump closes the view and finds the list it stood over, filtered.
  {
    const page = newPage(new Map(), SCRIPT, (p) => p.enableHistory({}));
    const data = threadData();
    data.messages[0].labels = ["kvm"];
    data.messages[1].labels = ["kvm"];
    // A card is found by its own words or by a reply, so the reply carries
    // it too: the first card is then the one the label leaves in sight.
    data.messages[2].labels = ["kvm"];
    page.threadingSupported = true;
    page.threads = data.threads;
    page.messages = data.messages;
    nameTranscriptDay(page);
    await signIn(page);
    await page.settle();
    await press(page, page.el("scroll-area"), "3", { ctrlKey: true });
    await page.settle();
    assert.equal(page.el("screen-main").getAttribute("data-columns"), "list", "fixture: Ctrl+3 didn't show the thread list");
    await chooseMode(page, "transcripts");
    await page.settle();
    assert.equal(page.el("transcripts-view").hidden, false, "fixture: Transcripts didn't cover the list");
    await openSettings(page);
    await labelButton(page).click();
    await page.settle();
    await page.settle();
    filtered(page, "Transcripts over the list");
    assert.equal(page.el("screen-main").getAttribute("data-columns"), "list",
      "Transcripts over the list: the label took the list's layout away");
    assert.deepStrictEqual(unfiltered(page, "discord-log").map((li) => li.getAttribute("data-id")), ["200", "201"],
      "Transcripts over the list: the list isn't filtered to the label");
    // The cards in sight, not only the hidden log behind them, once the
    // opening draw the search defers (`#3217`) lands: that refilter is what
    // makes them follow now no entry read redraws them, and nothing else
    // would notice it going.
    await passTime(page, 1000);
    assert.deepStrictEqual(page.el("side-cards").children
      .filter((li) => !li.hidden && !li.hasClass("search-hidden")).map((li) => li.getAttribute("data-id")),
      [data.threads[0].id],
      "Transcripts over the list: the cards in sight aren't filtered to the label");
  }

  // Over sign-in there's no channel to jump to, and since `#3469`
  // there's no label to jump with either: the client sends nothing
  // without a token, where this used to read the labels with an empty
  // bearer and then refuse the press. The guard behind the press
  // still stands for a list a forget somehow left drawn; what a
  // reader can reach is what's staged here.
  {
    const page = newPage();
    const messages = backlog(2);
    messages[0].labels = ["kvm"];
    page.messages = messages;
    await page.settle();
    const from = page.requests.length;
    await press(page, page.el("screen-signin"), ",", { ctrlKey: true });
    await page.settle();
    await page.settle();
    assert.equal(page.screen(), "settings", "fixture: Settings didn't open over sign-in");
    assert.equal(labelButton(page), undefined,
      "Settings over sign-in offered labels nobody had a token to read");
    assert.deepStrictEqual(page.requests.slice(from).filter((one) => one.includes("/labels")), [],
      "the labels were read without a token");
    assert.equal(page.screen(), "settings", "a label over sign-in showed the main screen");
    assert.equal(page.el("search-field").hidden, true, "a label over sign-in opened the channel's bar");
    assert.equal(page.el("screen-main").getAttribute("data-searching"), null,
      "a label over sign-in marked the hidden main screen as searching");
  }
});
