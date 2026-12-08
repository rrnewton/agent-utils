// The app page's tests: "Go to message" — the modal a keystroke opens to jump
// to a message by its number (`#2927 goto-message`).
//
// One feature's file of the suite tests/js/voice_page.test.mjs runs, against the fixture in
// ./fixture.mjs. Run with the rest of the suite, or alone: node --test tests/js/page/goto-message.mjs.
//
// The server's half — what a number resolves to, strictly in its channel — is
// tested in ../../goto_refs.rs; the reading of the typed text in
// ../foundation/gotoref.test.mjs. Here the fixture's resolve route answers as
// the server's does, and the walks check the modal, the chord, and the jump:
// the same landing a tapped short reference gives, Back included.

import assert from "node:assert/strict";

import { CHANNEL, HTML_CODE, SCRIPT, backFacts, focused, longMessage, message, newPage, press, pressHere,
  rowWithId, showDiscord, signIn, statusText, test, threadData, untilDeepLink } from "./fixture.mjs";

/** The channel the walks read: two threads, a tall tail, and a message citing a number in the mangled shape. */
function gotoData() {
  const data = threadData();
  const citing = message({ id: "300", content: "the answer is in (:1863): and 🧵60" });
  const fillers = Array.from({ length: 12 }, (_unused, i) =>
    message({ id: `${310 + i}`, content: longMessage(`filler ${i}`) }));
  return { messages: [...data.messages, citing, ...fillers], threads: data.threads };
}

/** Two drafts off screen from the citing message: thread B's box and a reply to 204. */
function twoDraftsStored() {
  const epoch = Date.UTC(2026, 7, 19, 14, 5, 0);
  const composerKey = JSON.stringify([CHANNEL.id, "spaces/A/threads/another"]);
  return new Map([
    ["vibe-talk.channel-drafts", JSON.stringify({ [composerKey]: "composer draft for B" })],
    ["vibe-talk.voice.drafts", JSON.stringify({ 204: "draft words for 204" })],
    ["vibe-talk.quick-reply-drafts", JSON.stringify({})],
    ["vibe-talk.draft-ledger", JSON.stringify([
      { kind: "composer", key: composerKey, channel: CHANNEL.id, at: epoch - 5 * 60_000 },
      { kind: "reply", key: "204", channel: CHANNEL.id, at: epoch - 3 * 3_600_000 },
    ])],
  ]);
}

/** A page on `gotoData`'s channel, history kept, scrolled up to the citing message, refs seeded. */
async function gotoPage({ platform = null, stored = new Map() } = {}) {
  const page = newPage(stored, SCRIPT, (p) => {
    p.enableHistory();
    if (platform) p.setPlatform(platform);
  });
  const data = gotoData();
  page.threadingSupported = true;
  page.threads = data.threads;
  page.shortRefs.set("message:1863", { channel: CHANNEL.id, message: "204", thread: "spaces/A/threads/another" });
  page.shortRefs.set("thread:60", { channel: CHANNEL.id, thread: "spaces/A/threads/one & two" });
  page.shortRefs.set("slug:runner-wedged", { channel: CHANNEL.id, thread: "spaces/A/threads/one & two" });
  await signIn(page);
  await showDiscord(page, data.messages);
  await page.settle();
  const area = page.el("scroll-area");
  const row = rowWithId(page, "300");
  assert.ok(row, "fixture: the citing message is not drawn");
  area.scrollTop += row.getBoundingClientRect().top - area.getBoundingClientRect().top - 40;
  await area.dispatch("scroll");
  await page.settle();
  return page;
}

/** Open the modal by its chord and hand back the field. */
async function openGoto(page, fields = { ctrlKey: true, metaKey: true }) {
  const event = await press(page, page.el("scroll-area"), "m", fields);
  assert.equal(event.defaulted, false, "the chord was left to the browser");
  assert.equal(page.el("goto-message").hidden, false, "the chord did not open the modal");
  const field = page.el("goto-message-field");
  assert.equal(focused(page), field, "the modal's field does not hold the focus");
  return field;
}

/** Type `text` into the open modal and press Enter. */
async function gotoEnter(page, text) {
  const field = page.el("goto-message-field");
  field.value = text;
  await press(page, field, "Enter");
}

test("`#2927 goto-message`: Ctrl+Cmd+M and Ctrl+Alt+M open the modal with its field focused; Esc closes it and gives the focus back; Cmd+M alone is left to the browser", async () => {
  const page = await gotoPage();
  const field = await openGoto(page);
  assert.match(HTML_CODE, /id="goto-message" role="dialog" aria-modal="true"/, "the box is not a modal dialog in the markup");
  await press(page, field, "Escape");
  assert.equal(page.el("goto-message").hidden, true, "Esc did not close the modal");
  assert.notEqual(focused(page), field, "the focus stayed in the closed modal");

  await openGoto(page, { ctrlKey: true, altKey: true });
  await pressHere(page, "Escape");
  assert.equal(page.el("goto-message").hidden, true, "Esc did not close the modal the second time");

  const plain = await press(page, page.el("scroll-area"), "m", { metaKey: true });
  assert.equal(plain.defaulted, true, "plain Cmd+M was taken from the browser");
  assert.equal(page.el("goto-message").hidden, true, "plain Cmd+M opened the modal");
});

test("`#2927 goto-message`: '(:1863):', the shape agents produce, jumps to the message — landed in its thread as one history entry — and Back returns to the citing message", async () => {
  const page = await gotoPage();
  const before = { length: page.history.length, top: rowWithId(page, "300").getBoundingClientRect().top };
  await openGoto(page);
  await gotoEnter(page, "(:1863):");
  await untilDeepLink(page, () => rowWithId(page, "204")?.getAttribute("data-landed") === "true");
  assert.equal(page.el("goto-message").hidden, true, "the modal stayed open over the landing");
  // A message held in this view lands in place, expanded and marked, as a
  // tapped :email: reference lands; its thread context is the row's own.
  assert.equal(rowWithId(page, "204").getAttribute("data-landed"), "true", "the message was not landed on");
  assert.equal(rowWithId(page, "204").getAttribute("data-linked"), "true", "the landed message carries no linked mark");
  assert.equal(page.history.length - before.length, 1, "the jump did not push exactly one entry");
  assert.deepStrictEqual(backFacts(page), { depth: 1, tag: "jump" }, "the jump is not one level over the channel");
  assert.ok(page.gotoResolveCalls.some((path) => path.includes("kind=message") && path.includes("n=1863")),
    "the number was not resolved by the server route");

  await page.browserBack();
  await untilDeepLink(page, () => statusText(page) === "Back where you were.");
  assert.equal(page.left, false, "Back after the jump left the app");
  assert.ok(Math.abs(rowWithId(page, "300").getBoundingClientRect().top - before.top) <= 1,
    "Back did not put the reader back on the citing message");
});

test("`#2927 goto-message`: ':thread:60' drills into the thread at its root, and the thread's slug does the same", async () => {
  const page = await gotoPage();
  await openGoto(page);
  await gotoEnter(page, ":thread:60");
  await untilDeepLink(page, () => rowWithId(page, "201")?.getAttribute("data-linked") === "true");
  assert.equal(page.el("goto-message").hidden, true);
  assert.equal(page.el("thread-select").value, "thread:spaces/A/threads/one & two");
  assert.equal(rowWithId(page, "201").getAttribute("data-linked"), "true", "the thread's root was not highlighted");

  await page.browserBack();
  await untilDeepLink(page, () => page.el("thread-heading").hidden);
  await openGoto(page);
  await gotoEnter(page, "🧵runner-wedged");
  await untilDeepLink(page, () => rowWithId(page, "201")?.getAttribute("data-linked") === "true");
  assert.equal(page.el("thread-select").value, "thread:spaces/A/threads/one & two");
});

test("`#2927 goto-message`: a pasted chat link jumps to its message", async () => {
  const page = await gotoPage();
  await openGoto(page);
  await gotoEnter(page, `https://discord.com/channels/100000000000000009/${CHANNEL.id}/200`);
  await untilDeepLink(page, () => rowWithId(page, "200")?.getAttribute("data-landed") === "true");
  assert.equal(page.el("goto-message").hidden, true);
  assert.equal(rowWithId(page, "200").getAttribute("data-landed"), "true");
});

test("`#2927 goto-message`: a jump taken over the Drafts list returns to it on Back, as a draft's own jump does", async () => {
  const page = await gotoPage({ stored: twoDraftsStored() });
  assert.equal(page.el("draft-chip").hidden, false, "fixture: the Draft chip is not up");
  await page.el("draft-chip").click();
  await page.settle();
  assert.equal(page.el("drafts-list").hidden, false, "fixture: the Drafts list did not open");

  await press(page, focused(page), "m", { ctrlKey: true, metaKey: true });
  assert.equal(page.el("goto-message").hidden, false, "the chord did not open the box over the list");
  assert.equal(page.el("drafts-list").hidden, true, "the list stayed up under the box");
  await gotoEnter(page, "(:1863):");
  await untilDeepLink(page, () => rowWithId(page, "204")?.getAttribute("data-landed") === "true");
  assert.equal(rowWithId(page, "204").getAttribute("data-landed"), "true", "the jump did not land on the message");

  await page.browserBack();
  await untilDeepLink(page, () => page.el("drafts-list").hidden === false);
  assert.equal(page.el("drafts-list").hidden, false, "Back did not reopen the Drafts list");
  await page.browserBack();
  await page.settle();
  assert.equal(page.el("drafts-list").hidden, true, "the second Back left the list up");
  assert.equal(page.left, false, "Back left the app");
});

test("`#2927 goto-message`: what resolves to nothing stays in the open modal with plain words and moves nothing", async () => {
  const page = await gotoPage();
  const before = { calls: page.gotoResolveCalls.length };
  await openGoto(page);
  // Opening the box is itself one Back level; a refusal adds nothing past it.
  const opened = page.history.length;

  await gotoEnter(page, "424242");
  assert.equal(page.el("goto-message").hidden, false, "an unknown number closed the modal");
  assert.match(page.el("goto-message-error").textContent, /424242/, "the saying does not name the number");
  assert.match(HTML_CODE, /id="goto-message-error"[^>]*role="alert"/, "the saying is not an alert in the markup");
  assert.equal(page.history.length, opened, "an unknown number moved the page");

  await gotoEnter(page, ":issue:1565");
  assert.equal(page.el("goto-message").hidden, false);
  assert.match(page.el("goto-message-error").textContent, /issue/i, "an issue number is not answered as one");
  assert.equal(page.gotoResolveCalls.length, before.calls + 1, "an issue number was sent to the resolve route");

  await gotoEnter(page, "hello there");
  assert.equal(page.el("goto-message").hidden, false);
  assert.match(page.el("goto-message-error").textContent, /number|link/i, "unrecognised text is not answered plainly");
  assert.equal(page.history.length, opened);
  assert.equal(focused(page), page.el("goto-message-field"), "the focus left the modal on a refusal");
});

test("`#2927 goto-message`: the bar button opens the modal, carries the chord for assistive tech, and the list of keys names the chord on the reader's keyboard", async () => {
  const page = await gotoPage();
  const button = page.el("goto-message-open");
  // The button stands in the open search bar, not floating beside the closed
  // glass: floating there it took the glass's corner and stood the glass over
  // the thread list's heading.
  assert.equal(button.hidden, true, "the Go to message button floats beside the closed glass");
  await page.el("search-toggle").dispatch("click");
  await page.settle();
  assert.equal(button.hidden, false, "the Go to message button is not on the open bar");
  assert.match(button.getAttribute("aria-keyshortcuts") || "", /Control\+Meta\+M/, "the button does not carry the chord");
  await button.dispatch("click");
  await page.settle();
  assert.equal(page.el("goto-message").hidden, false, "the button did not open the modal");
  await pressHere(page, "Escape");

  await press(page, page.el("scroll-area"), "?");
  const keysText = page.el("keyboard-keys").text();
  assert.match(keysText, /Go to a message/, "the list of keys does not say the chord");
  assert.match(keysText, /Ctrl\+Alt\+M/, "the list of keys does not name Ctrl+Alt+M off a Mac");

  const mac = await gotoPage({ platform: "MacIntel" });
  await press(mac, mac.el("scroll-area"), "?");
  assert.match(mac.el("keyboard-keys").text(), /Ctrl\+Cmd\+M/, "the list of keys does not name Ctrl+Cmd+M on a Mac");
});
