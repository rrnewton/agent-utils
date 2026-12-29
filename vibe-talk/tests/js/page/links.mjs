// The app page's tests: the links in a message and under Links, and opening them in the app.
//
// One feature's file of the suite tests/js/voice_page.test.mjs runs, against the fixture in
// ./fixture.mjs. Run with the rest of the suite, or alone: node --test tests/js/page/links.mjs.

import assert from "node:assert/strict";

import { moduleForTests } from "../../../web/build.mjs";

import { cycleView, CHANNEL, DISCORD_POLL_MS, OTHER_CHANNEL, CSS, GLYPHS, HOLD_MS, HTML_CODE, PRESENT_ROWS, REPO, SCRIPT, PAGE_CODE, SCRIPT_CODE, SETTINGS,
  assertMarkupContains, assistantSays, atBottomOf, backFacts, backlog, brokenModule, brokenScript,
  chooseMode, nameTranscriptDay, openTranscriptDay, cssBlock, cssRules, doneButton, enterChannel, enterDocs, inReadingMode, linkPairs, linksOf, longMessage, message, mouseTo, newPage,
  focused, forwardTimeline, pagedTimeline, passTime, pickThread, press, reReadChannel, readAloudMessages, reloadWith, reopenedChannel, replyButton,
  replyInStream, rowMore, savedScopes, json,
  rowMoreButton, rowMoreMenu, rowState, rowWithId, search, showDiscord, showLinks, sideIds, sideRow, signIn,
  sourceConstant, startTalking, statusText, storedPin, tapKind, tapPin, test, threadBadge, threadData, twoColumns,
  turnTodoOn, unfiltered, untilDeepLink, upstreamReadButton, togglePinned, serveByChannel, TOKEN_STORAGE_KEY, storageChanged, recoverCredential } from "./fixture.mjs";

// --- `#543 in-app-message-links` ----------------------------------------------------------------------
//
// The server marks a link to a chat message with what it names (src/message_links.rs, tested there);
// these walks hand the page bodies as the server writes them and check what it does with the mark: a
// link to a channel this server reads is drawn as the app's and jumps, every jump is one history entry,
// and Back puts the reader back where they were, one jump at a time.

const IN_APP_LINKS = "vibe-talk.voice.in-app-links";
const MSG_LINK_ATTRS = 'target="_blank" rel="noopener noreferrer nofollow"';

/** A message whose body is one link to `href`, marked `mark` as the server marks one, its text `text`. */
function linkMessage(id, href, mark, text = href) {
  const escaped = href.replace(/&/g, "&amp;");
  return message({
    id, content: `see ${href}`,
    content_html: `<p>see <a href="${escaped}" data-msg="${mark}" ${MSG_LINK_ATTRS}>${text.replace(/&/g, "&amp;")}</a></p>\n`,
  });
}

/** The mark of a link to `message` in `channel`, a reply in `thread` when there is one. */
const msgMark = (channel, message, thread = "") =>
  ["discord", channel, message, thread].map((part) => encodeURIComponent(part)).join(":");

/** A message whose body is one document link, marked `data-doc` as the server marks one (`#1073`). */
function docLinkMessage(id, key, href) {
  return message({
    id, content: `read ${href}`,
    content_html: `<p>read <a href="${href}" data-doc="${key}" ${MSG_LINK_ATTRS}>the guide</a></p>\n`,
  });
}

/** The first link drawn in `row`. */
const linkIn = (row) => row.descendants().find((node) => node.tagName === "a");

/** A tap on `anchor` as a finger makes it: what the page did with the browser's own act is returned. */
async function tapLink(page, anchor, extra = {}) {
  const event = { button: 0, prevented: false, preventDefault() { this.prevented = true; }, stopPropagation() {}, ...extra };
  await anchor.dispatch("click", event);
  await page.settle();
  return event;
}

const REPLY_HREF = "https://discord.com/channels/100000000000000009/1110000000000000001/204";
const ROOT_HREF = "https://discord.com/channels/100000000000000009/1110000000000000001/200";

/**
 * `threadData`'s channel, tall: a message linking to the second thread's answer (`204`), a dozen long
 * fillers after it, so the reader is scrolled up to the link, and the answer itself linking back to the
 * channel's first message (`200`) for a second jump.
 */
function linkedThreadData() {
  const data = threadData();
  const another = data.messages[4].thread;
  data.messages[4] = linkMessage("204", ROOT_HREF, msgMark(CHANNEL.id, "200"));
  data.messages[4].thread = another;
  const link = linkMessage("300", REPLY_HREF, msgMark(CHANNEL.id, "204", "spaces/A/threads/another"));
  const fillers = Array.from({ length: 12 }, (_unused, i) =>
    message({ id: `${310 + i}`, content: longMessage(`filler ${i}`) }));
  return { messages: [...data.messages, link, ...fillers], threads: data.threads };
}

/** A page on `linkedThreadData`'s channel that keeps a session history, scrolled up to the link. */
async function linkedPage({ script = SCRIPT, stored = new Map() } = {}) {
  const page = newPage(stored, script, (p) => p.enableHistory());
  const data = linkedThreadData();
  page.threadingSupported = true;
  page.threads = data.threads;
  await signIn(page);
  await showDiscord(page, data.messages);
  await page.settle();
  const area = page.el("scroll-area");
  const row = rowWithId(page, "300");
  assert.ok(row, "fixture: the message with the link is not drawn");
  area.scrollTop += row.getBoundingClientRect().top - area.getBoundingClientRect().top - 40;
  await area.dispatch("scroll");
  await page.settle();
  return page;
}

test("`#543 in-app-message-links`: a marked link to a channel this app reads is drawn as the app's, named by where it goes; one to another channel, an unmarked one and every one with the switch off are left as written", async () => {
  const page = newPage();
  await signIn(page);
  const elsewhere = "https://discord.com/channels/1/1999999999999999999/5";
  const rows = await showDiscord(page, [
    linkMessage("8000000000000000100", REPLY_HREF, msgMark(CHANNEL.id, "204", "spaces/A/threads/another")),
    linkMessage("8000000000000000101", ROOT_HREF, msgMark(CHANNEL.id, "200"), "the plan"),
    linkMessage("8000000000000000102", elsewhere, msgMark("1999999999999999999", "5")),
    message({ id: "8000000000000000103", content: "x",
      content_html: `<p><a href="https://example.com/a" ${MSG_LINK_ATTRS}>https://example.com/a</a></p>\n` }),
  ]);
  const [reply, named, other, plain] = rows.map(linkIn);
  assert.ok(reply.hasAttribute("data-in-app"), "a link to a message here is not the app's");
  assert.equal(reply.text(), "#lead team › reply", "a link whose text was its address is not named by where it goes");
  assert.equal(reply.getAttribute("href"), REPLY_HREF, "the address under the link changed");
  assert.equal(reply.getAttribute("title"), "Opens here", "a link's tooltip carries its raw address");
  assert.ok(named.hasAttribute("data-in-app"));
  assert.equal(named.text(), "the plan", "a link its writer named lost the name");
  assert.ok(!other.hasAttribute("data-in-app"), "a link to a channel this app does not read was taken");
  assert.equal(other.text(), elsewhere);
  assert.ok(!plain.hasAttribute("data-in-app"));
  // A tap on the one to another channel is the browser's: nothing prevented.
  assert.equal((await tapLink(page, other)).prevented, false, "a link to a channel not read was kept from leaving");
  // A new tab asked for is the browser's too.
  assert.equal((await tapLink(page, reply, { ctrlKey: true })).prevented, false, "Ctrl+click was taken from the browser");

  // The switch, ON by default, and off: every link is as written again, and its tap leaves.
  assert.equal(page.el("in-app-links").checked, true, "message links are not kept in the app by default");
  await page.el("in-app-links").setChecked(false);
  assert.equal(page.storage.get(IN_APP_LINKS), "0", "the choice was not kept");
  const off = linkIn(rowWithId(page, "8000000000000000100"));
  assert.ok(!off.hasAttribute("data-in-app"), "with the switch off a link was still the app's");
  assert.equal(off.text(), REPLY_HREF);
  assert.equal((await tapLink(page, off)).prevented, false, "with the switch off a tap was still kept in the app");
  assert.ok(SETTINGS.SYNCED_SETTING_KEYS.includes(page.pure("IN_APP_LINKS_KEY")), "the switch is not one of the synced settings");
  // The pure reading of a mark: four escaped parts, an absent one empty; nothing else is one.
  assert.deepStrictEqual(GLYPHS.messageLinkRef("gchat:spaces%2FA:spaces%2FA%2Fmessages%2FT.M:"),
    { service: "gchat", channel: "spaces/A", message: "spaces/A/messages/T.M", thread: null });
  assert.equal(GLYPHS.messageLinkRef("slack:C1:2"), null);
  assert.equal(GLYPHS.messageLinkRef(":C1::"), null);
});

test("`#3510 discord-short-links`: a full Discord thread link the server placed under its parent and drew as ✉️942 is this app's, and its tap is kept in the app", async () => {
  const page = newPage();
  await signIn(page);
  const full = "https://discord.com/channels/1538907155300745000/1581805555037638708/1581807588520099933";
  await showDiscord(page, [
    linkMessage("8000000000000000100", full, msgMark(CHANNEL.id, "1581807588520099933", "1581805555037638708"), "✉️942"),
    message({ id: "8000000000000000101", content: "after" }),
  ]);
  await page.settle();
  const link = linkIn(rowWithId(page, "8000000000000000100"));
  assert.equal(link.text(), "✉️942", "the page renamed the server's short link");
  assert.ok(link.hasAttribute("data-in-app"), "a placed Discord thread link is not the app's");
  assert.equal(link.getAttribute("href"), full, "the Discord address under the link changed");
  assert.equal(link.getAttribute("title"), "Opens here");
  const tap = await tapLink(page, link);
  assert.equal(tap.prevented, true, "the tap was left to the browser, which would leave the app");
});

// `#3510 discord-short-links`, the page's own rows. Fixing the server's render cache wasn't
// enough, because the page keeps rendered rows of its own: a delta carries message changes
// rather than render changes, a full newest-page reconcile can wait fifteen minutes, saved
// `content_html` survived reloads, and a row older than the newest page stayed external until
// some read happened to carry it again. Every timeline answer now carries the stamp of the
// link knowledge its bodies were drawn under, and a moved stamp makes the page redraw the
// held rows a link could change, by id, from the server's own copy.

const STAMP_THREAD = "1581805555037638708";
const STAMP_MESSAGE = "1581807588520099933";
const STAMP_FULL = `https://discord.com/channels/1538907155300745000/${STAMP_THREAD}/${STAMP_MESSAGE}`;
/** The full link as the server drew it before it knew the thread: the thread as a channel. */
const externalLink = (id, lead = "see") => message({
  id, content: `${lead} ${STAMP_FULL} for the answer`,
  content_html: `<p>${lead} <a href="${STAMP_FULL}" data-msg="${msgMark(STAMP_THREAD, STAMP_MESSAGE)}" ${MSG_LINK_ATTRS}>${STAMP_FULL}</a> for the answer</p>\n`,
});
/** What the server's copy answers for that row once a snapshot has placed and numbered it. */
const placedBody = (held, lead = "see") => ({
  content: held.content,
  content_html: `<p>${lead} <a href="${STAMP_FULL}" data-msg="${msgMark(CHANNEL.id, STAMP_MESSAGE, STAMP_THREAD)}" data-shortref="email" ${MSG_LINK_ATTRS}>✉️942</a> for the answer</p>\n`,
});

test("`#3510 discord-short-links`: a delta whose render stamp moved redraws the held rows it does not carry, keeping place and Done, and asks once", async () => {
  const page = newPage();
  page.threadingSupported = true;
  const older = externalLink("8000000000000000100");
  // A bare number the server couldn't resolve stayed ordinary words, with no HTML at all,
  // and an unknown emoji stayed dotted: both can change when a snapshot lands.
  const bare = message({ id: "8000000000000000101", content: "message 942 has the answer" });
  const dotted = message({ id: "8000000000000000102", content: "and ✉️942 too",
    content_html: "<p>and <span class=\"shortref-unknown\">✉️942</span> too</p>\n" });
  const fillers = Array.from({ length: 12 }, (_unused, i) =>
    message({ id: String(8000000000000000200 + i), content: longMessage(`filler ${i}`) }));
  page.messages = [older, bare, dotted, ...fillers];
  page.dealtWith.add(older.id);
  page.renderStamp = "stamp-a";
  const server = forwardTimeline(page);
  await signIn(page);
  await showDiscord(page, page.messages);
  await page.settle();
  assert.equal(linkIn(rowWithId(page, older.id)).text(), STAMP_FULL,
    "the premise is the whole external address on screen");
  assert.ok(!linkIn(rowWithId(page, older.id)).hasAttribute("data-in-app"));
  assert.equal(rowWithId(page, older.id).getAttribute("data-archived"), "true");
  assert.equal(page.renderedBodiesCalls.length, 0, "a first read asked for a redraw it did not need");
  // The reader is scrolled up to the older row, as somebody reading a backlog is.
  const area = page.el("scroll-area");
  area.scrollTop += rowWithId(page, older.id).getBoundingClientRect().top - area.getBoundingClientRect().top - 40;
  await area.dispatch("scroll");
  await page.settle();
  const top = rowWithId(page, older.id).getBoundingClientRect().top;

  // A snapshot lands on the server and somebody posts. The poll is a delta, so it carries
  // the new message and none of the rows above; only the stamp says their bodies are old.
  page.copyBodies.set(older.id, placedBody(older));
  page.copyBodies.set(bare.id, { content: bare.content,
    content_html: `<p><a href="${STAMP_FULL}" data-msg="${msgMark(CHANNEL.id, STAMP_MESSAGE, STAMP_THREAD)}" data-shortref="email" ${MSG_LINK_ATTRS}>message 942</a> has the answer</p>\n` });
  page.copyBodies.set(dotted.id, { content: dotted.content,
    content_html: `<p>and <a href="${STAMP_FULL}" data-msg="${msgMark(CHANNEL.id, STAMP_MESSAGE, STAMP_THREAD)}" data-shortref="email" ${MSG_LINK_ATTRS}>✉️942</a> too</p>\n` });
  const fresh = message({ id: "8000000000000000300", content: "posted after the snapshot",
    timestamp: new Date(Date.parse(fillers[fillers.length - 1].timestamp) + 60000).toISOString() });
  server.post(fresh);
  page.renderStamp = "stamp-b";
  const reads = server.reads.length;
  await reReadChannel(page);
  await page.settle();
  assert.ok(server.reads.slice(reads).some((read) => read.after !== null),
    "the premise is a delta poll, not a full read that would carry the rows itself");
  assert.equal(page.renderedBodiesCalls.length, 1,
    `one bounded catch-up, not ${page.renderedBodiesCalls.length}`);
  assert.deepStrictEqual(
    [...page.renderedBodiesCalls[0].body.message_ids].sort(),
    [older.id, bare.id, dotted.id].sort(),
    "only the held rows a link could change were asked for");
  const link = linkIn(rowWithId(page, older.id));
  assert.equal(link.text(), "✉️942", "the row no delta carried still shows the whole address");
  assert.ok(link.hasAttribute("data-in-app"), "the redrawn link is not the app's");
  assert.equal(linkIn(rowWithId(page, bare.id)).text(), "message 942");
  assert.ok(linkIn(rowWithId(page, bare.id)).hasAttribute("data-in-app"));
  assert.equal(linkIn(rowWithId(page, dotted.id)).text(), "✉️942");
  assert.equal(rowWithId(page, older.id).getAttribute("data-archived"), "true",
    "the redraw took Done off the row");
  assert.ok(Math.abs(rowWithId(page, older.id).getBoundingClientRect().top - top) <= 1,
    `the redraw moved the reader from ${top} to ${rowWithId(page, older.id).getBoundingClientRect().top}`);
  const saved = savedScopes(page)[CHANNEL.id];
  assert.equal(saved.renderStamp, "stamp-b", "the saved copy does not say what it was drawn under");
  assert.ok(saved.messages.find((m) => m.id === older.id).content_html.includes("✉️942"),
    "the saved copy kept the external body for the next reload");
  // The same stamp again is no change, however often the poll runs.
  await reReadChannel(page);
  await page.settle();
  assert.equal(page.renderedBodiesCalls.length, 1, "an unmoved stamp asked again");
});

test("`#3510 discord-short-links`: saved rows older than the newest page redraw after a reload, and a row the copy lacks keeps no stale HTML", async () => {
  const first = newPage();
  first.threadingSupported = true;
  const older = externalLink("8000000000000000100");
  const lost = externalLink("8000000000000000101", "also");
  const newest = message({ id: "8000000000000000300", content: "the newest words",
    timestamp: new Date(Date.parse(lost.timestamp) + 60000).toISOString() });
  first.messages = [older, lost, newest];
  first.renderStamp = "stamp-a";
  forwardTimeline(first);
  await signIn(first);
  await showDiscord(first, first.messages);
  await first.settle();
  assert.equal(savedScopes(first)[CHANNEL.id].renderStamp, "stamp-a");

  // A reload after the snapshot landed. The newest page holds one row, so neither older
  // row comes back on a read; the saved copy is all the page has of them. The server's copy
  // holds the first and has lost the second, as an erased or aged-out copy would.
  let server = null;
  const page = reloadWith(first.storage, [older, lost, newest], (p) => {
    p.threadingSupported = true;
    p.renderStamp = "stamp-b";
    p.copyBodies.set(older.id, placedBody(older));
    server = forwardTimeline(p);
    server.newestLimit = 1;
  });
  await reopenedChannel(page);
  await page.settle();
  await page.settle();
  assert.equal(page.renderedBodiesCalls.length, 1, "the reload never caught its saved rows up");
  assert.equal(linkIn(rowWithId(page, older.id)).text(), "✉️942",
    "a saved row older than the newest page stayed external after the reload");
  assert.ok(linkIn(rowWithId(page, older.id)).hasAttribute("data-in-app"));
  const saved = savedScopes(page)[CHANNEL.id];
  assert.ok(saved.messages.find((m) => m.id === older.id).content_html.includes("✉️942"));
  // The row the copy lacks isn't saved as current, and its stale HTML isn't saved at all:
  // the stamp stays where it was, so a later reload tries again rather than trusting it.
  assert.equal(saved.renderStamp, "stamp-a", "a catch-up that couldn't finish claimed the new stamp");
  const savedLost = saved.messages.find((m) => m.id === lost.id);
  assert.ok(!savedLost.content_html, `stale HTML survived in the saved copy: ${savedLost.content_html}`);
  assert.equal(savedLost.content, lost.content, "the words themselves went with the HTML");
  // One ask per stamp in this page's life, whatever the poll does next.
  await reReadChannel(page);
  await page.settle();
  assert.equal(page.renderedBodiesCalls.length, 1, "a row the copy lacks made every poll ask again");
});

test("`#3510 discord-short-links`: a flat channel's kept older rows redraw too, and its saved page says the stamp", async () => {
  // Discord with its thread API off is flat, and a flat channel keeps no store: its rows
  // hold their messages, and a newest page that says older history exists keeps the rows
  // below it exactly as they were drawn.
  const page = newPage();
  const older = externalLink("8000000000000000100");
  const newest = message({ id: "8000000000000000300", content: "the newest words",
    timestamp: new Date(Date.parse(older.timestamp) + 60000).toISOString() });
  let window = [older, newest];
  page.renderStamp = "stamp-a";
  page.channelPage = async () => json(200, { channel: CHANNEL, messages: window,
    has_more: true, next_before: String(window[0].id), dismissed: [], render_stamp: page.renderStamp });
  await signIn(page);
  await showDiscord(page, window);
  await page.settle();
  assert.equal(linkIn(rowWithId(page, older.id)).text(), STAMP_FULL);
  assert.equal(savedScopes(page)[CHANNEL.id].renderStamp, "stamp-a");
  const fresh = message({ id: "8000000000000000400", content: "posted after the snapshot",
    timestamp: new Date(Date.parse(newest.timestamp) + 60000).toISOString() });
  window = [newest, fresh];
  page.copyBodies.set(older.id, placedBody(older));
  page.renderStamp = "stamp-b";
  await reReadChannel(page);
  await page.settle();
  assert.equal(page.renderedBodiesCalls.length, 1);
  assert.deepStrictEqual(page.renderedBodiesCalls[0].body.message_ids, [older.id]);
  assert.equal(linkIn(rowWithId(page, older.id)).text(), "✉️942",
    "a flat channel's kept row stayed external");
  assert.equal(savedScopes(page)[CHANNEL.id].renderStamp, "stamp-b");
});

test("`#3469` beside `#3510`: a pending render-stamp read doesn't replay over the replacement, and its stamp isn't spent", async () => {
  // The catch-up request was stale-safe through the API client, and nothing
  // else about the stamp was. A read noted while the catch-up was out stood
  // in `pending`; where the replacement's own read carried the flight's
  // channel and stamp, `noteRead` didn't replace it, so the old flight's
  // `finally` replayed the old payload over the fresh store and asked again
  // for rows the replacement had just read whole.
  const page = newPage();
  page.threadingSupported = true;
  const older = externalLink("8000000000000000100");
  const fillers = Array.from({ length: 3 }, (_unused, i) =>
    message({ id: String(8000000000000000200 + i), content: longMessage(`filler ${i}`) }));
  page.messages = [older, ...fillers];
  page.renderStamp = "stamp-a";
  const server = forwardTimeline(page);
  await signIn(page);
  await showDiscord(page, page.messages);
  await page.settle();
  assert.equal(savedScopes(page)[CHANNEL.id].renderStamp, "stamp-a");

  // The stamp moves and the catch-up goes out, held on the wire. It moves
  // again behind it, which is the read `pending` keeps.
  page.copyBodies.set(older.id, placedBody(older));
  page.holdRenderedBodies = true;
  const at = (message, minutes) => new Date(Date.parse(message.timestamp) + minutes * 60000).toISOString();
  const fresh = message({ id: "8000000000000000300", content: "posted after the first snapshot",
    timestamp: at(fillers.at(-1), 1) });
  server.post(fresh);
  page.renderStamp = "stamp-b";
  await reReadChannel(page);
  await page.settle();
  assert.equal(page.renderedBodiesCalls.length, 1, "fixture: no catch-up went out");
  assert.equal(page.pendingRenderedBodies.length, 1, "fixture: the catch-up isn't held");
  const fresher = message({ id: "8000000000000000400", content: "posted after the second",
    timestamp: at(fresh, 1) });
  server.post(fresher);
  page.renderStamp = "stamp-c";
  await reReadChannel(page);
  await page.settle();
  assert.equal(page.renderedBodiesCalls.length, 1,
    "fixture: the second read asked at once, so nothing stands in pending");

  // The link knowledge moves back, and another tab's token arrives. The
  // replacement's read therefore carries the flight's own stamp — the shape
  // that left the old pending payload exactly where it was.
  page.renderStamp = "stamp-b";
  page.storage.set(TOKEN_STORAGE_KEY, "write-token-ssssssssssssssss");
  await storageChanged(page);
  await recoverCredential(page);
  await page.settle();
  assert.ok(rowWithId(page, older.id), "fixture: recovery didn't read the channel");
  assert.equal(page.renderedBodiesCalls.length, 1,
    "the replacement's whole read needed a catch-up it shouldn't");
  let saved = savedScopes(page)[CHANNEL.id];
  assert.equal(saved.renderStamp, "stamp-b",
    "the old flight kept the replacement from noting its own read");
  assert.ok(saved.messages.find((m) => m.id === older.id).content_html.includes(STAMP_FULL),
    "the replacement's current row lost its HTML in the saved copy");

  // The old answer lands at last. Its continuation and its `finally` both
  // stand down: no pending replay, no second ask, and the saved copy the
  // replacement wrote is still the one standing.
  page.holdRenderedBodies = false;
  for (const release of page.pendingRenderedBodies.splice(0)) release();
  await page.settle();
  await page.settle();
  assert.equal(page.renderedBodiesCalls.length, 1,
    "a pending old payload asked for the replacement's rows again");
  saved = savedScopes(page)[CHANNEL.id];
  assert.equal(saved.renderStamp, "stamp-b", "the old flight moved the saved stamp");
  assert.ok(saved.messages.find((m) => m.id === older.id).content_html.includes(STAMP_FULL),
    "the old payload marked a current row stale and stripped its HTML");

  // And the stamp it would have spent is still the replacement's to try:
  // the same move to stamp-c catches the held row up for real.
  const latest = message({ id: "8000000000000000500", content: "posted after the recovery",
    timestamp: at(fresher, 1) });
  server.post(latest);
  page.renderStamp = "stamp-c";
  await reReadChannel(page);
  await page.settle();
  assert.equal(page.renderedBodiesCalls.length, 2,
    "the replacement's stamp was already spent, so its catch-up never ran");
  assert.deepStrictEqual(page.renderedBodiesCalls[1].body.message_ids, [older.id]);
  assert.equal(linkIn(rowWithId(page, older.id)).text(), "✉️942");
  assert.equal(savedScopes(page)[CHANNEL.id].renderStamp, "stamp-c");
});

test("`#543 in-app-message-links`: a tap jumps to a reply — its thread opens over All and the message is landed — as ONE history entry, and Back puts the reader back in All on the message their eye was on, at the same height", async () => {
  const page = await linkedPage();
  const area = page.el("scroll-area");
  const before = { index: page.history.index, facts: backFacts(page), top: rowWithId(page, "300").getBoundingClientRect().top,
    scroll: area.scrollTop };
  assert.equal(page.el("thread-select").value, "flat", "fixture: the channel did not open in All");
  assert.ok(before.scroll > 0, "fixture: the reader is not scrolled up the list");
  const tap = await tapLink(page, linkIn(rowWithId(page, "300")));
  assert.equal(tap.prevented, true, "the tap was left to the browser, which would leave the app");
  await untilDeepLink(page, () => rowWithId(page, "204")?.getAttribute("data-landed") === "true");
  assert.equal(page.el("thread-heading").hidden, false, "the jump did not open the reply's thread");
  assert.equal(page.el("thread-select").value, "thread:spaces/A/threads/another");
  assert.equal(rowWithId(page, "204").getAttribute("data-landed"), "true", "the linked reply was not landed on");
  // The index, not the length (`#3359`): choosing a mode goes back through the popup's
  // entry, so a forward entry may stand above the reader and a push cuts it off.
  assert.equal(page.history.index - before.index, 1, "the jump did not push exactly one entry");
  assert.deepStrictEqual(backFacts(page), { depth: 1, tag: "jump" }, "the jump is not one level over the channel");

  await page.browserBack();
  await untilDeepLink(page, () => page.el("thread-heading").hidden && statusText(page) === "Back where you were.");
  assert.equal(page.left, false, "Back after a jump left the app");
  assert.equal(page.el("thread-heading").hidden, true, "Back did not close the thread the jump opened");
  assert.equal(page.el("thread-select").value, "flat", "Back did not return to All");
  assert.deepStrictEqual(backFacts(page), { depth: 0, tag: "top" });
  const back = rowWithId(page, "300");
  assert.ok(back, "the message with the link is not drawn after Back");
  assert.ok(Math.abs(back.getBoundingClientRect().top - before.top) <= 1,
    `Back put the reader's message at ${back.getBoundingClientRect().top}, not ${before.top}`);
  // At the top, Back is the browser's as ever: the jump left nothing behind to spend a press on.
  await page.browserBack();
  assert.equal(page.left, true, "a Back at the top after a jump and its return did not leave the app");

  // NEGATIVE CONTROL: with no way back from a jump, Back lands and leaves the thread open.
  const deaf = await linkedPage({ script: await brokenModule([{ file: "src/view/shell/navigation.ts", find: '    else if (tag === "jump") returnFromLinkJump();\n', replace: "\n" }]) });
  await tapLink(deaf, linkIn(rowWithId(deaf, "300")));
  await untilDeepLink(deaf, () => rowWithId(deaf, "204")?.getAttribute("data-landed") === "true");
  await deaf.browserBack();
  await deaf.settle();
  assert.equal(deaf.el("thread-heading").hidden, false, "the control without a return closed the thread anyway");
});

test("`#1082 documents-back-chain`: a document link in a message opens the reader as ONE jump entry, and Back returns to the channel on the linking message, not to the documents list", async () => {
  const key = "github:octo/widgets@main:docs/guide.md";
  const href = "https://github.com/octo/widgets/blob/main/docs/guide.md";
  const page = newPage(new Map(), SCRIPT, (p) => p.enableHistory());
  page.documents = [{ key, title: "The guide", content: "# The guide\n\nAll the words.\n", outline: ["The guide"] }];
  // `linkedThreadData`'s tall channel, its message-link swapped for a document one.
  const data = linkedThreadData();
  const at = data.messages.findIndex((m) => m.id === "300");
  const stamp = data.messages[at].timestamp;
  data.messages[at] = docLinkMessage("300", key, href);
  data.messages[at].timestamp = stamp;
  page.threadingSupported = true;
  page.threads = data.threads;
  await signIn(page);
  await showDiscord(page, data.messages);
  await page.settle();
  const area = page.el("scroll-area");
  const row = rowWithId(page, "300");
  assert.ok(row, "fixture: the message with the document link is not drawn");
  area.scrollTop += row.getBoundingClientRect().top - area.getBoundingClientRect().top - 40;
  await area.dispatch("scroll");
  await page.settle();
  const before = { index: page.history.index, top: rowWithId(page, "300").getBoundingClientRect().top };
  assert.ok(area.scrollTop > 0, "fixture: the reader is not scrolled up to the link");

  const tap = await tapLink(page, linkIn(rowWithId(page, "300")));
  assert.equal(tap.prevented, true, "the document link was left to the browser");
  await untilDeepLink(page, () => !page.el("docs-reader").hidden && page.el("doc-title").text().includes("The guide"));
  assert.equal(page.tab(), "docs", "the document link did not open the Documents view");
  assert.equal(page.history.index - before.index, 1, "the document jump did not push exactly one entry");
  assert.deepStrictEqual(backFacts(page), { depth: 1, tag: "jump" }, "the document open is not one jump level over the channel");

  await page.browserBack();
  await untilDeepLink(page, () => !page.el("pane-discord").hidden && statusText(page) === "Back where you were.");
  assert.equal(page.left, false, "Back from the document left the app");
  assert.equal(page.tab(), "discord", "Back landed on the documents list, not the channel it came from");
  assert.deepStrictEqual(backFacts(page), { depth: 0, tag: "top" });
  const back = rowWithId(page, "300");
  assert.ok(back, "the linking message is not drawn after Back");
  assert.ok(Math.abs(back.getBoundingClientRect().top - before.top) <= 1,
    `Back put the linking message at ${back.getBoundingClientRect().top}, not ${before.top}`);
});

test("`#1326 doc-link-bare-url`: document links in a bullet in a thread reply — a bare one ending its sentence and a parenthesised one — open the reader, and a modified tap still leaves", async () => {
  const bareKey = "github:octo/widgets@main:ai_docs/design.md";
  const bareHref = "https://github.com/octo/widgets/blob/main/ai_docs/design.md";
  const parenKey = "github:octo/gizmo@main:.minibeads/issues/gizmo-833.md";
  const parenHref = "https://github.com/octo/gizmo/blob/main/.minibeads/issues/gizmo-833.md";
  const page = newPage(new Map(), SCRIPT, (p) => p.enableHistory());
  page.documents = [
    { key: bareKey, title: "Design doc", content: "# Design doc\n\nWords.\n", outline: ["Design doc"] },
    { key: parenKey, title: "Issue doc", content: "# Issue doc\n\nWords.\n", outline: ["Issue doc"] },
  ];
  const data = threadData();
  const second = data.messages[4].thread;
  const stamp = data.messages[4].timestamp;
  // The body as the server renders that reply (`render.rs`): the bullets a
  // list, each bare address shortened, the sentence's dot outside its anchor.
  data.messages[4] = message({
    id: "204", content: `see ${bareHref}`,
    content_html: `<p>head</p>\n<ul>\n<li><strong>Never built.</strong> The design is here: <a href="${bareHref}" data-doc="${bareKey}" title="${bareHref}" ${MSG_LINK_ATTRS}>widgets:design.md</a>. It covers things. The issue (#833 (<a href="${parenHref}" data-doc="${parenKey}" title="${parenHref}" ${MSG_LINK_ATTRS}>gizmo:gizmo-833.md</a>), is open.</li>\n</ul>\n`,
    thread: second,
  });
  data.messages[4].timestamp = stamp;
  page.threadingSupported = true;
  page.threads = data.threads;
  await signIn(page);
  await showDiscord(page, data.messages);
  await page.settle();
  page.el("thread-select").value = "thread:spaces/A/threads/another";
  await page.el("thread-select").dispatch("change");
  await page.settle();
  const row = rowWithId(page, "204");
  assert.ok(row, "fixture: the reply is not drawn in its thread");
  const anchors = row.descendants().filter((node) => node.tagName === "a");
  assert.equal(anchors.length, 2, "fixture: the reply does not draw both links");
  const [bare, paren] = anchors;
  assert.equal(bare.getAttribute("data-doc"), bareKey, "the bare link lost its mark");
  assert.equal(paren.getAttribute("data-doc"), parenKey, "the parenthesised link lost its mark");
  assert.ok(bare.hasAttribute("data-in-app"), "the bare document link in a bullet was not wired");
  assert.ok(paren.hasAttribute("data-in-app"), "the parenthesised document link was not wired");
  assert.equal((await tapLink(page, bare, { ctrlKey: true })).prevented, false,
    "Ctrl+click on the bare link was taken from the browser");
  assert.equal((await tapLink(page, bare, { metaKey: true })).prevented, false,
    "Cmd+click on the bare link was taken from the browser");
  const tap = await tapLink(page, bare);
  assert.equal(tap.prevented, true, "a plain tap on the bare link was left to the browser");
  await untilDeepLink(page, () => !page.el("docs-reader").hidden && page.el("doc-title").text().includes("Design doc"));
  assert.equal(page.tab(), "docs", "the bare link did not open the Documents view");
  await page.browserBack();
  await untilDeepLink(page, () => !page.el("pane-discord").hidden);
  const again = rowWithId(page, "204").descendants().filter((node) => node.tagName === "a");
  const parenTap = await tapLink(page, again[1]);
  assert.equal(parenTap.prevented, true, "a plain tap on the parenthesised link was left to the browser");
  await untilDeepLink(page, () => !page.el("docs-reader").hidden && page.el("doc-title").text().includes("Issue doc"));
  assert.equal(page.tab(), "docs", "the parenthesised link did not open the Documents view");
});

test("`#1082 documents-back-chain`: list -> document -> Back lands on the list, and a further Back is the browser's as ever", async () => {
  const page = newPage(new Map(), SCRIPT, (p) => p.enableHistory());
  page.documents = [{ key: "paste:listed", title: "Listed report", content: "# Listed report\n\nWords.\n", outline: ["Listed report"] }];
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
  await untilDeepLink(page, () => !page.el("docs-reader").hidden);
  assert.deepStrictEqual(backFacts(page), { depth: 1, tag: "document" }, "a list open is not its one document level");

  await page.browserBack();
  await untilDeepLink(page, () => !page.el("docs-list-view").hidden && page.el("docs-reader").hidden);
  assert.equal(page.tab(), "docs", "Back from a list-opened document left the Documents view");
  assert.equal(page.left, false);
  assert.deepStrictEqual(backFacts(page), { depth: 0, tag: "top" });
  await page.browserBack();
  assert.equal(page.left, true, "a Back past the chain's start did not behave as Back does at the top");
});

test("`#543 in-app-message-links`: JUMPS STACK — a link in the landed reply jumps on to a root in Main's view, two entries deep; Back returns to the reply in its thread, and Back again to All, one jump at a time", async () => {
  const page = await linkedPage();
  const start = rowWithId(page, "300").getBoundingClientRect().top;
  await tapLink(page, linkIn(rowWithId(page, "300")));
  await untilDeepLink(page, () => rowWithId(page, "204")?.getAttribute("data-landed") === "true");
  // The second link, in the reply the first landed on: to the channel's first message, a root.
  await tapLink(page, linkIn(rowWithId(page, "204")));
  await untilDeepLink(page, () => page.el("thread-heading").hidden && rowWithId(page, "200")?.getAttribute("data-landed") === "true");
  assert.equal(page.el("thread-heading").hidden, true, "a jump to a root stayed in the thread, which cannot show it");
  assert.equal(page.el("thread-select").value, "flat", "a jump to a root from a thread opened from All did not go back to All");
  assert.deepStrictEqual(backFacts(page), { depth: 2, tag: "jump" }, "the second jump is not a level over the first");

  await page.browserBack();
  await untilDeepLink(page, () => !page.el("thread-heading").hidden && rowWithId(page, "204"));
  assert.equal(page.el("thread-select").value, "thread:spaces/A/threads/another", "the first Back did not return to the reply's thread");
  assert.deepStrictEqual(backFacts(page), { depth: 1, tag: "jump" });
  await page.browserBack();
  await untilDeepLink(page, () => page.el("thread-heading").hidden && statusText(page) === "Back where you were.");
  assert.equal(page.el("thread-select").value, "flat", "the second Back did not return to All");
  assert.deepStrictEqual(backFacts(page), { depth: 0, tag: "top" });
  assert.ok(Math.abs(rowWithId(page, "300").getBoundingClientRect().top - start) <= 1,
    "the second Back did not put the reader back on the message they started from");
  assert.equal(page.left, false);
});

test("`#543 in-app-message-links`: what the reader opens after landing is a level over the jump, and the jump's own thread closed by its ← Back still leaves the jump for the gesture", async () => {
  const page = await linkedPage();
  await tapLink(page, linkIn(rowWithId(page, "300")));
  await untilDeepLink(page, () => rowWithId(page, "204")?.getAttribute("data-landed") === "true");
  // Settings over the landed reply: its own entry, closed first.
  await page.el("open-settings").click();
  await page.settle();
  assert.deepStrictEqual(backFacts(page), { depth: 2, tag: "settings" });
  await page.browserBack();
  assert.equal(page.screen(), "main", "the gesture did not close Settings first");
  assert.equal(page.el("thread-heading").hidden, false, "closing Settings undid the jump too");
  assert.deepStrictEqual(backFacts(page), { depth: 1, tag: "jump" });
  // The thread the jump opened, left by its own ← Back: the jump still stands, and the gesture undoes it.
  await page.el("thread-back").click();
  await page.settle();
  await page.traverse();
  assert.deepStrictEqual(backFacts(page), { depth: 1, tag: "jump" }, "leaving the jump's thread took the jump's entry with it");
  await page.browserBack();
  await untilDeepLink(page, () => statusText(page) === "Back where you were.");
  assert.equal(page.left, false);
  assert.equal(page.el("thread-select").value, "flat");
  assert.deepStrictEqual(backFacts(page), { depth: 0, tag: "top" });
});

test("`#543 in-app-message-links`: a Back while the jump still walks back for its message ends the walk — nothing lands over the place put back", async () => {
  const page = newPage(new Map(), SCRIPT, (p) => p.enableHistory());
  const all = pagedTimeline(page, { steps: 4, size: 4 });
  const newest = all[all.length - 1];
  const href = `https://discord.com/channels/100000000000000009/${CHANNEL.id}/${all[1].id}`;
  newest.content_html = `<p>see <a href="${href}" data-msg="${msgMark(CHANNEL.id, all[1].id)}" ${MSG_LINK_ATTRS}>${href}</a></p>\n`;
  // Every step back is held until the test lets it go, so the reader's Back comes mid-walk.
  const serve = page.timeline;
  let release = () => {};
  const held = new Promise((resolve) => { release = resolve; });
  page.timeline = async (path, options) => {
    if (/[?&]before=/.test(path)) await held;
    return serve(path, options);
  };
  await signIn(page);
  await showDiscord(page, []);
  await page.settle();
  await linkIn(rowWithId(page, newest.id)).dispatch("click", { button: 0, preventDefault() {}, stopPropagation() {} });
  await passTime(page, 60);
  assert.deepStrictEqual(backFacts(page), { depth: 1, tag: "jump" }, "fixture: the jump is not under way");
  await page.browserBack();
  await untilDeepLink(page, () => statusText(page) === "Back where you were.");
  assert.deepStrictEqual(backFacts(page), { depth: 0, tag: "top" });
  release();
  for (let spins = 0; spins < 20; spins += 1) {
    await passTime(page, 60);
    await page.settle();
  }
  assert.notEqual(rowWithId(page, all[1].id)?.getAttribute("data-landed"), "true",
    "the walk the reader's Back ended landed on the linked message anyway");
  assert.doesNotMatch(page.el("status").textContent, /Here is the linked message/);
});

// --- `#2815 vibe-talk-draft-jump-pushes-back` ------------------------------------------------------------------
//
// The Draft chip's jump is a link jump: it records the reader's spot, takes a jump level, lands through the one
// target landing, and Back returns to the spot. Drafts are seeded as a previous session left them (their stores
// plus the ledger), which is how the owner meets them. Cases are grouped by what main does (cold review p1, M4):
// R1/R3/R4/R5 push no back entry on main; L1-L3 already return on main and lock what must not change.

const THREAD_A = "spaces/A/threads/one & two";
const THREAD_B = "spaces/A/threads/another";

const replyDraftStored = (id, words) => new Map([
  ["vibe-talk.voice.drafts", JSON.stringify({ [id]: words })],
  ["vibe-talk.draft-ledger", JSON.stringify([{ kind: "reply", key: id, channel: CHANNEL.id, at: 1000 }])],
]);

const composerDraftStored = (thread, words) => {
  const key = JSON.stringify([CHANNEL.id, thread]);
  return new Map([
    ["vibe-talk.channel-drafts", JSON.stringify({ [key]: words })],
    ["vibe-talk.draft-ledger", JSON.stringify([{ kind: "composer", key, channel: CHANNEL.id, at: 1000 }])],
  ]);
};

const quickDraftStored = (id, quote, words) => {
  const key = `${CHANNEL.id}\n${id}\n${quote}`;
  return new Map([
    ["vibe-talk.quick-reply-drafts", JSON.stringify({ [key]: words })],
    ["vibe-talk.draft-ledger", JSON.stringify([{ kind: "quick", key, channel: CHANNEL.id, at: 1000 }])],
  ]);
};

/** Tap the Draft chip, which the fixture must be offering. */
async function tapDraftChip(page) {
  assert.equal(page.el("draft-chip").hidden, false, "fixture: the Draft chip is not up");
  await page.el("draft-chip").click();
  await page.settle();
}

/** Scroll the list on screen so `row` stands just under its top, as `linkedPage` scrolls to its link. */
async function scrollRowUp(page, row) {
  const area = page.el("scroll-area");
  area.scrollTop += row.getBoundingClientRect().top - area.getBoundingClientRect().top - 40;
  await area.dispatch("scroll");
  await page.settle();
}

/** `linkedThreadData`, with thread A tall enough to stand part way up: nine more long answers in it. */
function tallThreadData() {
  const data = linkedThreadData();
  const first = data.messages[1].thread;
  const answers = Array.from({ length: 9 }, (_unused, i) =>
    message({ id: `${205 + i}`, content: longMessage(`first thread answer ${i}`), thread: { ...first, is_root: false } }));
  data.messages.splice(3, 0, ...answers);
  data.threads[0].reply_count = 10;
  return data;
}

/** A history-keeping page standing in thread A, part way up it, with `stored` drafts seeded. */
async function threadAPage({ stored = new Map(), script = SCRIPT } = {}) {
  const page = newPage(stored, script, (p) => p.enableHistory());
  const data = tallThreadData();
  page.threadingSupported = true;
  page.threads = data.threads;
  await signIn(page);
  await showDiscord(page, data.messages);
  await pickThread(page, `thread:${THREAD_A}`);
  const row = rowWithId(page, "202");
  assert.ok(row, "fixture: thread A's answer is not drawn");
  await scrollRowUp(page, row);
  return page;
}

test("`#2815 vibe-talk-draft-jump-pushes-back` R1: a composer draft in thread B jumps from thread A as ONE jump entry, and Back returns to thread A on the message the eye was on", async () => {
  const page = await threadAPage({ stored: composerDraftStored(THREAD_B, "composer draft for B") });
  const before = { top: rowWithId(page, "202").getBoundingClientRect().top, facts: backFacts(page) };
  assert.deepStrictEqual(before.facts, { depth: 1, tag: "thread" }, "fixture: thread A's entry is not the one standing");
  await tapDraftChip(page);
  await untilDeepLink(page, () => page.el("channel-compose-text").value === "composer draft for B");
  assert.equal(page.el("thread-select").value, `thread:${THREAD_B}`, "the Draft jump did not open thread B");
  assert.equal(page.el("thread-heading").hidden, false, "thread B's heading is not up");
  assert.deepStrictEqual(backFacts(page), { depth: 2, tag: "jump" }, "the Draft jump is not one jump level over thread A");
  assert.equal(page.el("draft-chip").hidden, true, "the chip still offers the composer on screen");
  assert.notEqual(statusText(page), "Here is the linked thread.", "a Draft jump spoke as a link");

  await page.browserBack();
  await untilDeepLink(page, () => page.el("thread-select").value === `thread:${THREAD_A}` && statusText(page) === "Back where you were.");
  assert.equal(page.left, false, "Back after a Draft jump left the app");
  assert.deepStrictEqual(backFacts(page), { depth: 1, tag: "thread" }, "Back did not leave thread A's own entry standing");
  assert.ok(Math.abs(rowWithId(page, "202").getBoundingClientRect().top - before.top) <= 1,
    `Back put thread A's message at ${rowWithId(page, "202").getBoundingClientRect().top}, not ${before.top}`);
  // The composer element is thread A's box now, shown at the foot: focus kept there is the page's
  // own text-field rule (`settleFocus`), not a stranded focus. Its words are A's, not B's.
  assert.equal(page.el("channel-compose-text").value, "", "the restored composer's words are not thread A's");
  assert.match(page.storage.get("vibe-talk.channel-drafts"), /composer draft for B/, "the return lost thread B's draft");

  // NEGATIVE CONTROL: with no way back from a jump, Back leaves thread B open.
  const deaf = await threadAPage({ stored: composerDraftStored(THREAD_B, "composer draft for B"),
    script: await brokenModule([{ file: "src/view/shell/navigation.ts", find: '    else if (tag === "jump") returnFromLinkJump();\n', replace: "\n" }]) });
  await tapDraftChip(deaf);
  await untilDeepLink(deaf, () => deaf.el("channel-compose-text").value === "composer draft for B");
  await deaf.browserBack();
  await deaf.settle();
  assert.equal(deaf.el("thread-select").value, `thread:${THREAD_B}`, "the control without a return left thread B anyway");
});

test("`#2815 vibe-talk-draft-jump-pushes-back` R3: a reply draft whose row is drawn but scrolled off lands in place as a jump, and two Backs return to the eye's message", async () => {
  const page = await linkedPage({ stored: replyDraftStored("204", "draft words for 204") });
  const before = { top: rowWithId(page, "300").getBoundingClientRect().top, index: page.history.index };
  await tapDraftChip(page);
  await untilDeepLink(page, () => replyInStream(page) && page.el("reply-text").value === "draft words for 204");
  assert.equal(page.el("thread-select").value, "flat", "a drawn-row Draft jump left All for the thread");
  assert.equal(rowWithId(page, "204").getAttribute("data-landed"), "true", "the draft's row was not landed through the one landing");
  assert.deepStrictEqual(backFacts(page), { depth: 2, tag: "reply" }, "the Draft jump is not a jump with the reply over it");
  assert.equal(page.history.index - before.index, 2, "the jump and its reply did not push their two entries");

  await page.browserBack();
  await untilDeepLink(page, () => !replyInStream(page));
  assert.deepStrictEqual(backFacts(page), { depth: 1, tag: "jump" }, "the first Back did not put only the reply down");
  await page.browserBack();
  await untilDeepLink(page, () => statusText(page) === "Back where you were.");
  assert.equal(page.left, false, "Back after a Draft jump left the app");
  assert.deepStrictEqual(backFacts(page), { depth: 0, tag: "top" });
  assert.ok(Math.abs(rowWithId(page, "300").getBoundingClientRect().top - before.top) <= 1,
    `Back put the eye's message at ${rowWithId(page, "300").getBoundingClientRect().top}, not ${before.top}`);
  assert.notEqual(focused(page)?.id, "reply-text", "the return left the focus in the hidden reply box");
  assert.match(page.storage.get("vibe-talk.voice.drafts"), /draft words for 204/, "the return lost the reply draft");

  // NEGATIVE CONTROL: with no way back from a jump, the second Back does not restore the spot.
  const deaf = await linkedPage({ stored: replyDraftStored("204", "draft words for 204"),
    script: await brokenModule([{ file: "src/view/shell/navigation.ts", find: '    else if (tag === "jump") returnFromLinkJump();\n', replace: "\n" }]) });
  await tapDraftChip(deaf);
  await untilDeepLink(deaf, () => replyInStream(deaf));
  await deaf.browserBack();
  await deaf.settle();
  await deaf.browserBack();
  await deaf.settle();
  assert.notEqual(statusText(deaf), "Back where you were.", "the control without a return said it returned");
});

test("`#2815 vibe-talk-draft-jump-pushes-back` R4: a quick-reply draft on a drawn row jumps with a back entry, and Back returns with the box put away and the draft kept", async () => {
  const page = await linkedPage({ stored: quickDraftStored("204", "second thread answer", "quick words for 204") });
  const before = rowWithId(page, "300").getBoundingClientRect().top;
  await tapDraftChip(page);
  await untilDeepLink(page, () => !page.el("quick-reply").hidden && page.el("quick-reply-text").value === "quick words for 204");
  assert.deepStrictEqual(backFacts(page), { depth: 1, tag: "jump" }, "the quick Draft jump pushed no jump entry");
  assert.equal(page.el("thread-select").value, "flat", "a drawn-row quick jump left All");

  await page.browserBack();
  await untilDeepLink(page, () => statusText(page) === "Back where you were.");
  assert.equal(page.left, false, "Back after a quick Draft jump left the app");
  assert.equal(page.el("quick-reply").hidden, true, "the quick box stayed up over the restored spot");
  assert.notEqual(focused(page)?.id, "quick-reply-text", "the return left the focus in the hidden quick box");
  assert.deepStrictEqual(backFacts(page), { depth: 0, tag: "top" });
  assert.ok(Math.abs(rowWithId(page, "300").getBoundingClientRect().top - before) <= 1,
    `Back put the eye's message at ${rowWithId(page, "300").getBoundingClientRect().top}, not ${before}`);
  assert.equal(page.el("draft-chip").hidden, false, "the chip does not offer the quick draft again");
  assert.match(page.storage.get("vibe-talk.quick-reply-drafts"), /quick words for 204/, "the return lost the quick draft");
});

test("`#2815 vibe-talk-draft-jump-pushes-back` L1+S-b: a reply draft not drawn in Main lands in its thread with no Linked mark or linked status, the address naming it, and Back still returns", async () => {
  const page = await linkedPage({ stored: replyDraftStored("204", "draft words for 204") });
  await pickThread(page, "main");
  await scrollRowUp(page, rowWithId(page, "300"));
  const before = rowWithId(page, "300").getBoundingClientRect().top;
  assert.equal(rowWithId(page, "204"), undefined, "fixture: the draft's message is drawn in Main");
  await tapDraftChip(page);
  await untilDeepLink(page, () => replyInStream(page) && page.el("reply-text").value === "draft words for 204");
  assert.equal(page.el("thread-select").value, `thread:${THREAD_B}`, "the not-drawn Draft jump did not land in the draft's thread");
  assert.equal(page.el("thread-heading").hidden, false, "thread B's heading is not up");
  assert.deepStrictEqual(backFacts(page), { depth: 2, tag: "reply" }, "the Draft jump is not a jump with the reply over it");
  assert.equal(rowWithId(page, "204").getAttribute("data-linked"), null, "a Draft landing set the Linked mark");
  assert.equal(rowWithId(page, "204").children.find((node) => node.className === "linked-marker"), undefined,
    "a Draft landing put the Linked note on the row");
  assert.notEqual(statusText(page), "Here is the linked message.", "a Draft jump spoke as a link");
  const address = page.history.addresses[page.history.addresses.length - 1] || "";
  assert.match(decodeURIComponent(address), /204/, "the address does not name the draft's message after the jump");

  await page.browserBack();
  await untilDeepLink(page, () => !replyInStream(page));
  await page.browserBack();
  await untilDeepLink(page, () => statusText(page) === "Back where you were.");
  assert.equal(page.el("thread-select").value, "main", "Back did not return to Main");
  assert.deepStrictEqual(backFacts(page), { depth: 0, tag: "top" });
  assert.ok(Math.abs(rowWithId(page, "300").getBoundingClientRect().top - before) <= 1,
    `Back put the eye's message at ${rowWithId(page, "300").getBoundingClientRect().top}, not ${before}`);
});

test("`#2815 vibe-talk-draft-jump-pushes-back` L3: the thread back arrow is unchanged — it leaves the Draft jump standing and Back then returns", async () => {
  const page = await threadAPage({ stored: composerDraftStored(THREAD_B, "composer draft for B") });
  const before = rowWithId(page, "202").getBoundingClientRect().top;
  await tapDraftChip(page);
  await untilDeepLink(page, () => page.el("channel-compose-text").value === "composer draft for B");
  await page.el("thread-back").click();
  await page.settle();
  await page.traverse();
  assert.equal(page.el("thread-select").value, "flat", "the arrow did not leave thread B for its origin view");
  assert.deepStrictEqual(backFacts(page), { depth: 2, tag: "jump" }, "leaving the jump's thread took the jump's entry with it");
  await page.browserBack();
  await untilDeepLink(page, () => page.el("thread-select").value === `thread:${THREAD_A}` && statusText(page) === "Back where you were.");
  assert.ok(Math.abs(rowWithId(page, "202").getBoundingClientRect().top - before) <= 1,
    `Back put thread A's message at ${rowWithId(page, "202").getBoundingClientRect().top}, not ${before}`);
});

test("`#2815 vibe-talk-draft-jump-pushes-back` R5: a reply draft drawn in the side column jumps in that column, two columns stay, and Back returns the side spot", async () => {
  const page = newPage(replyDraftStored("202", "side draft words"), SCRIPT, (p) => p.enableHistory());
  const data = threadData();
  page.threadingSupported = true;
  page.threads = data.threads;
  page.messages = data.messages;
  forwardTimeline(page);
  await signIn(page);
  await showDiscord(page, data.messages);
  await twoColumns(page);
  await page.settle();
  await threadBadge(rowWithId(page, "201")).click();
  await page.settle();
  assert.deepStrictEqual(sideIds(page), ["201", "202"], "fixture: the first thread is not on the right");
  const before = { top: sideRow(page, "202").getBoundingClientRect().top, facts: backFacts(page) };
  assert.deepStrictEqual(before.facts, { depth: 1, tag: "side" }, "fixture: the side thread's entry is not standing");
  await tapDraftChip(page);
  await untilDeepLink(page, () => page.el("reply-text").value === "side draft words");
  assert.deepStrictEqual(sideIds(page), ["201", "202"], "the side Draft jump folded the layout or left the thread");
  assert.deepStrictEqual(backFacts(page), { depth: 3, tag: "reply" }, "the side Draft jump is not a jump over the side thread with the reply over it");
  await page.browserBack();
  await untilDeepLink(page, () => backFacts(page).tag === "jump");
  assert.deepStrictEqual(sideIds(page), ["201", "202"], "the first Back left the side thread");
  await page.browserBack();
  await untilDeepLink(page, () => statusText(page) === "Back where you were.");
  assert.equal(page.left, false, "Back after a side Draft jump left the app");
  assert.deepStrictEqual(backFacts(page), { depth: 1, tag: "side" }, "Back did not leave the side thread's own entry standing");
  assert.deepStrictEqual(sideIds(page), ["201", "202"], "Back folded the layout");
  assert.ok(Math.abs(sideRow(page, "202").getBoundingClientRect().top - before.top) <= 1,
    `Back put the side message at ${sideRow(page, "202").getBoundingClientRect().top}, not ${before.top}`);
});

test("`#2815 vibe-talk-draft-jump-pushes-back` S-a: a Draft jump from a held read opens its box with the read still held", async () => {
  const stored = replyDraftStored("5001", "draft words for 5001");
  const page = newPage(stored, SCRIPT, (p) => p.enableHistory());
  const all = pagedTimeline(page, { steps: 4, size: 4 });
  await signIn(page);
  const rows = await inReadingMode(page, []);
  assert.ok(rows.length > 0, "fixture: no rows to read");
  const newest = rowWithId(page, all[all.length - 1].id);
  await newest.dispatch("click", {});
  await page.settle();
  assert.equal(page.el("read-aloud-label").text(), "Pause", "fixture: the read is not playing");
  await page.el("read-aloud").click();
  await page.settle();
  assert.equal(page.el("read-aloud-label").text(), "Resume", "fixture: the read is not held");
  const held = { count: page.el("read-steer-count").text(), players: page.players.length };
  await tapDraftChip(page);
  await untilDeepLink(page, () => replyInStream(page) && page.el("reply-text").value === "draft words for 5001");
  assert.equal(page.el("read-aloud-label").text(), "Resume", "the Draft jump started reading over its box");
  assert.equal(page.el("read-steer-count").text(), held.count, "the Draft jump moved the held read");
  assert.equal(page.players.length, held.players, "the Draft jump handed a new block to a player");
  assert.deepStrictEqual(backFacts(page), { depth: 2, tag: "reply" }, "the Draft jump is not a jump with the reply over it");
});

test("`#2815 vibe-talk-draft-jump-pushes-back` S-c: Draft pressed with a reply docked jumps to the next draft, and no Back press is wasted on the leftover entry", async () => {
  const page = await linkedPage({ stored: replyDraftStored("204", "draft words for 204") });
  await replyButton(rowWithId(page, "300")).click();
  await page.settle();
  assert.ok(replyInStream(page), "fixture: the reply did not open");
  await page.el("reply-text").setValue("docked words");
  await page.el("reply-text").dispatch("input", {});
  await page.settle();
  const before = rowWithId(page, "300").getBoundingClientRect().top;
  assert.deepStrictEqual(backFacts(page), { depth: 1, tag: "reply" }, "fixture: the docked reply's entry is not standing");
  // The chip offers 204's draft; the docked reply's own is on screen and passed over.
  await tapDraftChip(page);
  await untilDeepLink(page, () => replyInStream(page) && page.el("reply-text").value === "draft words for 204");
  assert.deepStrictEqual(backFacts(page), { depth: 2, tag: "jump" }, "the Draft jump is not a jump inside the docked reply's entry");
  await page.browserBack();
  await untilDeepLink(page, () => statusText(page) === "Back where you were.");
  assert.ok(Math.abs(rowWithId(page, "300").getBoundingClientRect().top - before) <= 1,
    `Back put the eye's message at ${rowWithId(page, "300").getBoundingClientRect().top}, not ${before}`);
  assert.deepStrictEqual(backFacts(page), { depth: 1, tag: "reply" },
    "the leftover reply entry does not stand for the reply still docked");
  assert.ok(replyInStream(page), "the return put the landed reply down");
  await page.browserBack();
  await untilDeepLink(page, () => !replyInStream(page));
  assert.deepStrictEqual(backFacts(page), { depth: 0, tag: "top" }, "the reply's entry was spent without closing it");
  assert.match(page.storage.get("vibe-talk.voice.drafts"), /docked words/, "the jump lost the docked draft it put down");
  assert.match(page.storage.get("vibe-talk.voice.drafts"), /draft words for 204/, "the return lost the landed draft");
});

test("`#2815 vibe-talk-draft-jump-pushes-back` S-d: a Back while the Draft jump still walks ends it — no box opens over the place put back", async () => {
  const stored = replyDraftStored("5001", "draft words for 5001");
  const page = newPage(stored, SCRIPT, (p) => p.enableHistory());
  const all = pagedTimeline(page, { steps: 4, size: 4 });
  const serve = page.timeline;
  let release = () => {};
  const held = new Promise((resolve) => { release = resolve; });
  page.timeline = async (path, options) => {
    if (/[?&]before=/.test(path)) await held;
    return serve(path, options);
  };
  await signIn(page);
  await showDiscord(page, []);
  await page.settle();
  assert.equal(page.el("draft-chip").hidden, false, "fixture: the Draft chip is not up");
  // Dispatched and not awaited: the press's own promise ends only when the held walk does.
  void page.el("draft-chip").dispatch("click", { button: 0, preventDefault() {}, stopPropagation() {} });
  await passTime(page, 60);
  assert.deepStrictEqual(backFacts(page), { depth: 1, tag: "jump" }, "fixture: the Draft jump is not under way");
  await page.browserBack();
  await untilDeepLink(page, () => statusText(page) === "Back where you were.");
  assert.deepStrictEqual(backFacts(page), { depth: 0, tag: "top" });
  release();
  for (let spins = 0; spins < 20; spins += 1) {
    await passTime(page, 60);
    await page.settle();
  }
  assert.equal(replyInStream(page), false, "the ended Draft walk opened its reply over the restored spot");
  assert.notEqual(rowWithId(page, all[1].id)?.getAttribute("data-landed"), "true",
    "the ended Draft walk landed on the draft's message anyway");
  assert.doesNotMatch(statusText(page), /Here is the linked message/);
  assert.match(page.storage.get("vibe-talk.voice.drafts"), /draft words for 5001/, "the ended walk lost the draft");
});

// --- `#2884 vibe-talk-scheduled-send-and-drafts-list`: the Drafts list -------------------------------
//
// Owner, 2026-12-07: "Drafts (when there is more than one) should bring me to a list of the drafts where I
// can see them and jump to one in-situ to see the context." With several drafts off screen (in any channel)
// the chip opens a list: each row the draft's place, its words and its age, newest first; a row opens its
// draft by `#2815`'s jump, marked as taken from the list, so Back puts the reader back AND reopens the list
// with that row focused, and a second Back closes it. One draft still jumps straight to it.

/** Every store and the ledger for `drafts`: `{kind, key, channel, at, words}` each. */
const draftsStored = (drafts) => {
  const stores = { composer: {}, reply: {}, quick: {} };
  for (const draft of drafts) stores[draft.kind][draft.key] = draft.words;
  return new Map([
    ["vibe-talk.channel-drafts", JSON.stringify(stores.composer)],
    ["vibe-talk.voice.drafts", JSON.stringify(stores.reply)],
    ["vibe-talk.quick-reply-drafts", JSON.stringify(stores.quick)],
    ["vibe-talk.draft-ledger", JSON.stringify(drafts.map(({ kind, key, channel, at }) => ({ kind, key, channel, at })))],
  ]);
};

const COMPOSER_B = JSON.stringify([CHANNEL.id, THREAD_B]);

/** The page's clock at load (the fixture's `clockMs` start); draft times are set against it. */
const PAGE_EPOCH = Date.UTC(2026, 7, 19, 14, 5, 0);

/** Thread B's box (newer) and a reply to `204` (older), both off screen from thread A. */
const twoDrafts = () => draftsStored([
  { kind: "composer", key: COMPOSER_B, channel: CHANNEL.id, at: PAGE_EPOCH - 5 * 60_000, words: "composer draft for B" },
  { kind: "reply", key: "204", channel: CHANNEL.id, at: PAGE_EPOCH - 3 * 3_600_000, words: "draft words for 204" },
]);

/** The Drafts list's row buttons, in order. */
const draftRows = (page) => page.el("drafts-list-rows").children.map((item) => item.children[0]);

/** The text of a list row's part (`place`, `words` or `age`). */
const rowPart = (row, part) => {
  const find = (node) => {
    if (!node || !node.children) return null;
    for (const child of node.children) {
      if (String(child.className || "").split(" ").includes(`drafts-list-${part}`)) return child;
      const deeper = find(child);
      if (deeper) return deeper;
    }
    return null;
  };
  return find(row)?.textContent ?? "";
};

test("`#2884 vibe-talk-scheduled-send-and-drafts-list` D1: with two drafts off screen the chip opens the Drafts list — place, words and age, newest first — as a menu level that Esc and Back close", async () => {
  const page = await threadAPage({ stored: twoDrafts() });
  assert.equal(page.el("draft-chip-label").textContent, "Drafts (2)", "fixture: the chip does not count both drafts");
  assert.match(page.el("draft-chip").getAttribute("title"), /Tap for the list/, "the chip's title still promises a round");
  await tapDraftChip(page);
  assert.equal(page.el("drafts-list").hidden, false, "the chip did not open the Drafts list");
  assert.equal(page.el("thread-select").value, `thread:${THREAD_A}`, "the chip jumped instead of listing");
  const rows = draftRows(page);
  assert.equal(rows.length, 2, "the list does not hold both drafts");
  assert.equal(rows[0].getAttribute("data-draft"), `composer\n${COMPOSER_B}`, "the newest draft is not first");
  // Thread B's root is not held while thread A is read, so its row names a thread without its words.
  assert.equal(rowPart(rows[0], "place"), `#${CHANNEL.label} · in a thread`, "the box's row does not say it is in a thread");
  assert.equal(rowPart(rows[0], "words"), "composer draft for B");
  // Ages as `briefAge` gives them on the page's own clock (it moves as the fixture passes time).
  const minutes = (at) => Math.floor((page.clock() - at) / 60_000);
  assert.equal(rowPart(rows[0], "age"), `${minutes(PAGE_EPOCH - 5 * 60_000)}m`, "the box's row does not say how long ago");
  assert.match(rowPart(rows[1], "place"), /^#.* · reply/, "the reply's row does not say it is a reply");
  assert.equal(rowPart(rows[1], "words"), "draft words for 204");
  assert.equal(rowPart(rows[1], "age"), `${Math.floor(minutes(PAGE_EPOCH - 3 * 3_600_000) / 60)}h`);
  assert.equal(rows[0].getAttribute("aria-label"),
    `Draft in #${CHANNEL.label} · in a thread, ${rowPart(rows[0], "age")} ago, composer draft for B`,
    "the row has no accessible name of place, age and words");
  assert.equal(focused(page), rows[0], "the list did not take the focus to its first row");
  assert.deepStrictEqual(backFacts(page), { depth: 2, tag: "menu:drafts" }, "the list is not a level over thread A");

  await press(page, rows[0], "ArrowDown");
  assert.equal(focused(page), draftRows(page)[1], "ArrowDown did not move to the next row");
  await press(page, focused(page), "Escape");
  // The page goes back through the list's entry; the browser lands that in a task of its own.
  await page.traverse();
  await page.settle();
  assert.equal(page.el("drafts-list").hidden, true, "Esc left the list up");
  assert.equal(focused(page)?.id, "draft-chip", "Esc did not give the focus back to the chip");
  assert.deepStrictEqual(backFacts(page), { depth: 1, tag: "thread" }, "closing the list left its entry standing");

  await tapDraftChip(page);
  assert.equal(page.el("drafts-list").hidden, false, "the chip did not open the list again");
  await page.browserBack();
  await page.settle();
  assert.equal(page.el("drafts-list").hidden, true, "Back left the list up");
  assert.equal(page.left, false, "Back on the list left the app");
  assert.equal(page.el("thread-select").value, `thread:${THREAD_A}`, "Back on the list moved the reader");
  assert.deepStrictEqual(backFacts(page), { depth: 1, tag: "thread" });

  // NEGATIVE CONTROL: without the list branch, the chip steps to a draft as before (`#2815`).
  const round = await threadAPage({ stored: twoDrafts(),
    script: await brokenModule([{ file: "src/view/channel/replysession.ts",
      find: "    if (draftsOffScreen().length > 1) {\n      deps.openDraftsList();\n      return;\n    }\n", replace: "" }]) });
  await tapDraftChip(round);
  await untilDeepLink(round, () => round.el("channel-compose-text").value === "composer draft for B");
  assert.equal(round.el("drafts-list").hidden, true, "the control without the list branch opened a list");
});

test("`#2884 vibe-talk-scheduled-send-and-drafts-list` D2: a row opens its draft in place as ONE jump in the list's place; Back puts the reader back and brings the list back on that row; Back again closes it on the spot", async () => {
  const page = await threadAPage({ stored: twoDrafts() });
  const before = rowWithId(page, "202").getBoundingClientRect().top;
  await tapDraftChip(page);
  draftRows(page)[0].click();
  // The box shows its words as it comes up; the jump focuses it once it stands.
  await untilDeepLink(page, () => page.el("channel-compose-text").value === "composer draft for B" &&
    focused(page)?.id === "channel-compose-text");
  assert.equal(page.el("drafts-list").hidden, true, "the row left the list up over its draft");
  assert.equal(page.el("thread-select").value, `thread:${THREAD_B}`, "the row did not open thread B");
  assert.equal(focused(page)?.id, "channel-compose-text", "the row did not focus the draft's box");
  assert.deepStrictEqual(backFacts(page), { depth: 2, tag: "jump" }, "the row's jump did not take the list's entry");

  await page.browserBack();
  await untilDeepLink(page, () => !page.el("drafts-list").hidden);
  assert.equal(page.el("thread-select").value, `thread:${THREAD_A}`, "Back did not put thread A back under the list");
  assert.equal(focused(page)?.getAttribute("data-draft"), `composer\n${COMPOSER_B}`, "the list came back without its row focused");
  assert.deepStrictEqual(backFacts(page), { depth: 2, tag: "menu:drafts" }, "the list came back without its own entry");
  assert.ok(Math.abs(rowWithId(page, "202").getBoundingClientRect().top - before) <= 1,
    `Back put thread A's message at ${rowWithId(page, "202").getBoundingClientRect().top}, not ${before}`);

  await page.browserBack();
  await page.settle();
  assert.equal(page.el("drafts-list").hidden, true, "the second Back left the list up");
  assert.equal(page.left, false, "the second Back left the app");
  assert.deepStrictEqual(backFacts(page), { depth: 1, tag: "thread" }, "the second Back did not leave thread A's own entry");
  assert.ok(Math.abs(rowWithId(page, "202").getBoundingClientRect().top - before) <= 1, "closing the list moved the reader");
  assert.match(page.storage.get("vibe-talk.channel-drafts"), /composer draft for B/, "the walk lost thread B's draft");

  // NEGATIVE CONTROL: without the list's return, Back puts the reader back with no list.
  const deaf = await threadAPage({ stored: twoDrafts(),
    script: await brokenModule([{ file: "src/view/shell/navigation.ts",
      find: "        deps.reopenDraftsList?.();\n", replace: "" }]) });
  await tapDraftChip(deaf);
  draftRows(deaf)[0].click();
  await untilDeepLink(deaf, () => deaf.el("channel-compose-text").value === "composer draft for B");
  await deaf.browserBack();
  await untilDeepLink(deaf, () => statusText(deaf) === "Back where you were.");
  await deaf.settle();
  assert.equal(deaf.el("drafts-list").hidden, true, "the control without a return brought the list back");
});

test("`#2884 vibe-talk-scheduled-send-and-drafts-list` D3: a reply row opens the reply on its message; Back puts the reply down, Back again returns to the list, and Back once more to the spot", async () => {
  const page = await threadAPage({ stored: twoDrafts() });
  await tapDraftChip(page);
  draftRows(page)[1].click();
  await untilDeepLink(page, () => replyInStream(page) && page.el("reply-text").value === "draft words for 204");
  assert.deepStrictEqual(backFacts(page), { depth: 3, tag: "reply" }, "the reply row is not a jump with the reply over it");
  await page.browserBack();
  await untilDeepLink(page, () => !replyInStream(page));
  assert.equal(page.el("drafts-list").hidden, true, "putting the reply down brought the list back early");
  await page.browserBack();
  await untilDeepLink(page, () => !page.el("drafts-list").hidden);
  assert.equal(page.el("thread-select").value, `thread:${THREAD_A}`);
  assert.equal(focused(page)?.getAttribute("data-draft"), "reply\n204", "the list came back on another row");
  await page.browserBack();
  await page.settle();
  assert.equal(page.el("drafts-list").hidden, true);
  assert.deepStrictEqual(backFacts(page), { depth: 1, tag: "thread" });
  assert.match(page.storage.get("vibe-talk.voice.drafts"), /draft words for 204/, "the walk lost the reply draft");
});

test("`#2884 vibe-talk-scheduled-send-and-drafts-list` D4: the chip counts drafts in other channels too; a main box's draft there opens that channel's box by the channel's jump, and Back returns to the list here", async () => {
  const other = message({ id: "3100000000000000002", channel_id: OTHER_CHANNEL.id, content: "elsewhere" });
  const stored = draftsStored([
    { kind: "composer", key: JSON.stringify([OTHER_CHANNEL.id, null]), channel: OTHER_CHANNEL.id, at: PAGE_EPOCH - 60_000, words: "main draft over there" },
    { kind: "reply", key: "204", channel: CHANNEL.id, at: PAGE_EPOCH - 3_600_000, words: "draft words for 204" },
  ]);
  const makePage = async (script = SCRIPT) => {
    const page = newPage(stored, script, (p) => p.enableHistory());
    const data = linkedThreadData();
    page.threadingSupported = true;
    page.threads = data.threads;
    page.channels = [{ ...CHANNEL }, { ...OTHER_CHANNEL }];
    serveByChannel(page, { [CHANNEL.id]: data.messages, [OTHER_CHANNEL.id]: [other] });
    await signIn(page);
    await showDiscord(page, []);
    await page.settle();
    await pickThread(page, "main");
    return page;
  };
  const page = await makePage();
  assert.equal(page.el("draft-chip-label").textContent, "Drafts (2)", "the chip does not count the other channel's draft");
  await tapDraftChip(page);
  const rows = draftRows(page);
  assert.equal(rowPart(rows[0], "place"), `#${OTHER_CHANNEL.label}`, "the other channel's row does not name its channel");
  rows[0].click();
  await untilDeepLink(page, () => page.el("channel-compose-text").value === "main draft over there" &&
    focused(page)?.id === "channel-compose-text");
  assert.equal(page.el("discord-channel").value, OTHER_CHANNEL.id, "the row did not take the reader to its channel");
  assert.equal(focused(page)?.id, "channel-compose-text", "the other channel's box did not take the focus");
  assert.deepStrictEqual(backFacts(page), { depth: 1, tag: "jump" }, "the channel's jump is not one jump level");
  assert.notEqual(statusText(page), `Here is #${OTHER_CHANNEL.label}.`, "a Draft jump spoke as a channel link");
  await page.browserBack();
  await untilDeepLink(page, () => !page.el("drafts-list").hidden);
  assert.equal(page.el("discord-channel").value, CHANNEL.id, "Back did not return to this channel");
  assert.deepStrictEqual(backFacts(page), { depth: 1, tag: "menu:drafts" });
  assert.match(page.storage.get("vibe-talk.channel-drafts"), /main draft over there/, "the walk lost the other channel's draft");

  // NEGATIVE CONTROL: counting the channel on screen alone (as before), one draft is offered and no list opens.
  const here = await makePage(await brokenModule([{ file: "src/view/channel/replysession.ts",
    find: "    return deps.draftQueries.draftsEverywhere().filter((draft) => !draftOnScreen(draft));\n",
    replace: "    return deps.draftQueries.draftsHere().filter((draft) => !draftOnScreen(draft));\n" }]));
  assert.equal(here.el("draft-chip-label").textContent, "Draft", "the control counting this channel alone counted two");
});

test("mark read through here targets the newest part without archiving the row", async () => {
  const page = newPage();
  page.upstreamReadMarkSupported = true;
  await signIn(page);
  const messages = [
    message({
      id: "8000000000000000100",
      content: "first half",
      timestamp: "2026-08-19T04:31:00.000Z",
    }),
    message({
      id: "8000000000000000101",
      content: "second half",
      timestamp: "2026-08-19T04:31:01.000Z",
    }),
  ];
  const rows = await showDiscord(page, messages);
  assert.equal(rows.length, 1, "the fixture did not produce one combined row");
  const control = upstreamReadButton(rows[0]);
  assert.equal(control.hidden, false, "the advertised provider action stayed hidden");
  // Named for what it changes: the chat service's own marker, for the whole space. Short on screen
  // under the group's "Mark read" caption, and whole to a screen reader (`#206 pin-message`).
  assert.equal(control.textContent, "In Discord only · whole space");
  assert.equal(control.getAttribute("aria-label"), "Mark read in Discord only · whole space");
  assert.match(control.getAttribute("title"), /Discord's own read marker for the whole space/);
  // It lives under the row's ⋯ menu, closed until asked for, so it costs the row no width.
  assert.equal(rowMore(rows[0]).hidden, false, "the ⋯ menu holding the action is not offered");
  assert.equal(rowMoreMenu(rows[0]).hidden, true, "the ⋯ menu was open before it was asked for");
  await rowMoreButton(rows[0]).click();
  assert.equal(rowMoreMenu(rows[0]).hidden, false, "⋯ did not open the menu");
  assert.equal(rowMoreButton(rows[0]).getAttribute("aria-expanded"), "true");

  await control.click();
  await page.settle();

  assert.deepStrictEqual(
    page.upstreamReadCalls,
    [{ message_id: "8000000000000000101" }],
    "the provider cursor stopped before the end of the combined row"
  );
  assert.deepStrictEqual(page.dismissCalls, [], "marking upstream silently archived the row here");
  assert.equal(rowMoreMenu(rows[0]).hidden, true, "the ⋯ menu stayed open after its action ran");
  assert.equal(rowState(page, 0).archived, "false");
  assert.match(page.el("status").textContent, /source chat provider/);
});

/** Check or uncheck a Links-menu box as a finger does (`setChecked`: the property, then `change`). */
async function checkLinksBox(page, id, on = true) {
  await page.el(id).setChecked(on);
  await page.settle();
}
const urlsOnly = (page, on = true) => checkLinksBox(page, "links-urls-only", on);
const includeLinkText = (page, on = true) => checkLinksBox(page, "links-include-text", on);
/** Each listed link as [all it says, where it goes]: a raw address is text-node parts, a name its own span. */
const listedPairs = (li) => linksOf(li).map((a) => [a.text(), a.getAttribute("href")]);

test("the Links filter sits right beside Pinned, only while the bar is open, and says what it does", async () => {
  // Markup: field, count, Links, Pinned, the glass — Links IMMEDIATELY before Pinned.
  assertMarkupContains("search-float", "links-filter");
  const bar = HTML_CODE.slice(HTML_CODE.indexOf('id="search-float"'));
  const at = (id) => bar.indexOf(`id="${id}"`);
  assert.ok(at("search-count") < at("links-filter") && at("links-filter") < at("labels-button"),
    "the Links filter is not between the count and Pinned");
  assert.equal(bar.slice(bar.indexOf("</button>", at("links-filter")) + "</button>".length, at("labels-button")).trim(),
    "<button", "something stands between Links and Pinned");
  // An icon in the house style, the same stroke, cap and join as the pin and the glass.
  const svgOf = (id) => {
    const from = bar.indexOf("<svg", at(id));
    return bar.slice(from, bar.indexOf(">", from));
  };
  for (const attribute of ['class="icon"', 'stroke-width="1.9"', 'stroke-linecap="round"', 'aria-hidden="true"']) {
    assert.ok(svgOf("links-filter").includes(attribute), `the link icon does not share ${attribute} with the pin`);
  }
  const markup = bar.slice(at("links-filter"), bar.indexOf(">", at("links-filter")));
  assert.match(markup, /aria-label="Show only messages with links"/);
  assert.match(markup, /aria-pressed="false"/);
  assert.match(markup, /class="icon-button"/);
  assert.match(cssBlock("#links-filter"), /width: var\(--toggle-hit\)/);
  // The Labels button beside it (`#1853`) keeps the bar's height, wider for its word.
  assert.match(cssBlock("#labels-button"), /height: var\(--toggle-hit\)/);
  assert.match(cssBlock("#links-filter[aria-pressed=\"true\"]"), /color: var\(--accent\)/, "Links on does not say so");

  const page = newPage();
  await signIn(page);
  await showDiscord(page, backlog(2));
  const filter = page.el("links-filter");
  assert.equal(filter.hidden, true, "the filter is offered before the search bar is open");
  await page.el("search-toggle").click();
  assert.equal(filter.hidden, false, "the open bar has no Links filter");
  assert.equal(page.el("labels-button").hidden, false);
  await filter.click();
  await page.settle();
  assert.equal(filter.getAttribute("aria-pressed"), "true", "the filter does not say it is on");
  // Over the call view too — it filters what the search filters — where Pinned is not offered.
  await cycleView(page);
  await page.settle();
  assert.equal(filter.hidden, false, "the Links filter is not offered over the call view");
  assert.equal(page.el("labels-button").hidden, true);
  assert.equal(filter.getAttribute("aria-pressed"), "true", "switching views turned the filter off");
  await cycleView(page);
  await page.settle();

  // Closing the bar turns it off with the text, and so does Escape: no filter is ever left in force
  // behind a control that is not on screen.
  await page.el("search-toggle").click();
  await page.settle();
  assert.equal(filter.getAttribute("aria-pressed"), "false", "the filter outlived the bar");
  assert.equal(filter.hidden, true);
  await showLinks(page);
  assert.equal(filter.getAttribute("aria-pressed"), "true");
  await page.el("search-field").dispatch("keydown", { key: "Escape" });
  await page.settle();
  assert.equal(filter.getAttribute("aria-pressed"), "false", "Escape left the filter on");
  assert.equal(unfiltered(page, "discord-log").length, 2, "a row stayed hidden after the filter went");
});

test("every form of link is found, named as written or by its address, and only http(s) becomes one", async () => {
  const page = newPage();
  await signIn(page);
  const cases = [
    ["markdown", "the [Docs](https://example.com/docs) for it", [["Docs", "https://example.com/docs"]]],
    ["angle with a name", "plan: <https://example.org/plan|the plan>", [["the plan", "https://example.org/plan"]]],
    ["angle", "plan: <https://example.org/bare>", [["https://example.org/bare", "https://example.org/bare"]]],
    ["bare, full stop after", "see https://example.com/c.", [["https://example.com/c", "https://example.com/c"]]],
    ["trailing punctuation and quotes",
      "(https://example.com/d), and 'https://example.com/e'! Or https://example.com/f? \"https://example.com/g\";",
      [["https://example.com/d", "https://example.com/d"], ["https://example.com/e", "https://example.com/e"],
        ["https://example.com/f", "https://example.com/f"], ["https://example.com/g", "https://example.com/g"]]],
    ["parentheses that pair are the address's",
      "https://en.wikipedia.org/wiki/Mercury_(planet) and [Venus](https://en.wikipedia.org/wiki/Venus_(planet))",
      [["https://en.wikipedia.org/wiki/Mercury_(planet)", "https://en.wikipedia.org/wiki/Mercury_(planet)"],
        ["Venus", "https://en.wikipedia.org/wiki/Venus_(planet)"]]],
    ["a query and a fragment", "https://example.com/s?q=a&b=c#top,",
      [["https://example.com/s?q=a&b=c#top", "https://example.com/s?q=a&b=c#top"]]],
    ["a title after the address", "[Guide](https://example.com/guide \"the guide\")", [["Guide", "https://example.com/guide"]]],
    ["the same address twice, named the second time",
      "https://example.com/h, again https://example.com/h and [the same page](https://example.com/h) then https://example.org/i",
      [["the same page", "https://example.com/h"], ["https://example.org/i", "https://example.org/i"]]],
    ["an unclosed name", "[Docs(https://example.com/m1)", [["https://example.com/m1", "https://example.com/m1"]]],
    ["an empty name", "[](https://example.com/m2)", [["https://example.com/m2", "https://example.com/m2"]]],
    ["an unclosed target", "[Docs](https://example.com/m3", [["https://example.com/m3", "https://example.com/m3"]]],
    ["no opening bracket", "Docs](https://example.com/m4)", [["https://example.com/m4", "https://example.com/m4"]]],
    ["a space before the target", "[Docs] (https://example.com/m5)", [["https://example.com/m5", "https://example.com/m5"]]],
    ["a script target hiding an address", "[x](javascript:alert(1)//https://example.com/n)",
      [["https://example.com/n", "https://example.com/n"]]],
  ];
  const none = [
    "[run](javascript:alert(1)) and [data](data:text/html,<b>x</b>) and [ftp](ftp://example.com/x)",
    "javascript:alert(2) data:text/html,x www.example.com/x mailto:someone@example.com",
    "xhttps://example.com/glued <mailto:someone@example.com|mail> http:// and https://",
  ];
  const messages = [
    ...cases.map(([, content], i) => message({ id: `81000000000000000${String(i).padStart(2, "0")}`, content })),
    ...none.map((content, i) => message({ id: `82000000000000000${String(i).padStart(2, "0")}`, content })),
  ];
  const rows = await showDiscord(page, messages);
  await showLinks(page);
  // Whole messages first; the listing (with link text, so a written name still shows) is checked for.
  assert.equal(unfiltered(page, "discord-log").length, cases.length, "a form of link did not keep its whole message");
  assert.ok(rows.every((li) => li.getAttribute("data-links-view") === null), "Links stripped a message before URLs only");
  await urlsOnly(page);
  await includeLinkText(page);
  for (const [i, [name, , expected]] of cases.entries()) {
    assert.deepStrictEqual(listedPairs(rows[i]),
      expected.map(([label, href]) => [label === href ? href : `${label} — ${href}`, href]), `${name}: ${cases[i][1]}`);
    for (const anchor of linksOf(rows[i])) {
      assert.equal(anchor.tagName, "a", `${name}: a link that is not a real link`);
      assert.equal(anchor.getAttribute("target"), "_blank", `${name}: a link that does not open a new tab`);
      assert.equal(anchor.getAttribute("rel"), "noopener noreferrer", `${name}: the new tab can reach back into this one`);
      assert.equal(anchor.getAttribute("title"), anchor.getAttribute("href"), `${name}: the address is not in the title`);
      assert.match(anchor.getAttribute("href"), /^https?:\/\//);
    }
  }
  for (const [i, content] of none.entries()) {
    const li = rows[cases.length + i];
    assert.deepStrictEqual(linkPairs(li), [], `a link was made out of: ${content}`);
    assert.equal(li.hasClass("search-hidden"), true, `a row with no http(s) link is shown: ${content}`);
  }
  // Nothing anywhere on the page became an href that is not http(s).
  for (const node of page.el("discord-log").descendants()) {
    const href = node.getAttribute("href");
    if (href !== null) assert.match(href, /^https?:\/\//, `an href of ${href}`);
  }
});

test("reading the links out of a message takes time that grows with its length, not with its square", async () => {
  // `#211 link-filter`, from review. Taking a bare address's unpaired closers off its end counted
  // the brackets of the whole address again for each one taken, and a bare address runs to the end
  // of its message: one address followed by 40,000 `)` — the longest message Slack allows, and
  // anyone in the channel can post it — took 15s in Node, on the page's one thread, and again on
  // every redraw of the row while Links is on. Two scans read a long way for an address that was
  // never going to pass: a run of `https:///` was read to its end once per repeat (1.9s), and a run
  // of `[a](` read the longest target for every bracket (0.6s). And a Markdown target that does start
  // as an address is read a character at a time, up to LINK_TARGET_MAX for every bracket (0.2s).
  const page = newPage();
  await signIn(page);
  const contents = [
    `see https://example.com/paren${")".repeat(40000)}`,
    `see https://example.org/square${"]".repeat(40000)}`,
    `see https://example.com/(both)${"(".repeat(100)}${")".repeat(39900)}`,
    "https:///".repeat(4444),
    "[a](".repeat(10000),
    "[a](https://example.com/(<".repeat(1500),
  ];
  const rows = await showDiscord(page, contents.map((content, i) => message({ id: String(9100 + i), content })));
  const started = performance.now();
  await showLinks(page);
  await urlsOnly(page);
  const took = performance.now() - started;
  // Still read right, at the edge of each: the closers with no partner go, the ones with one stay.
  assert.deepStrictEqual(linkPairs(rows[0]).map(([, href]) => href), ["https://example.com/paren"]);
  assert.deepStrictEqual(linkPairs(rows[1]).map(([, href]) => href), ["https://example.org/square"]);
  assert.deepStrictEqual(linkPairs(rows[2]).map(([, href]) => href),
    [`https://example.com/(both)${"(".repeat(100)}${")".repeat(100)}`]);
  assert.deepStrictEqual(linkPairs(rows[3]), [], "an address with no host became a link");
  assert.deepStrictEqual(linkPairs(rows[4]), [], "a bracket with no address became a link");
  assert.deepStrictEqual(linkPairs(rows[5]).map(([, href]) => href), ["https://example.com/("]);
  // Generous, because this host may be loaded: all six take tens of milliseconds here, and the
  // first one alone took fifteen seconds.
  assert.ok(took < 1500, `reading the links out of six 40,000-character messages took ${Math.round(took)}ms`);
});

// raw URL." What is pinned down here: the toggle and where it lives, which addresses are read out of
// a message and what each is called, the view that shows them, how it combines with the search text
// and with Pinned, what it says when it has nothing to show, and that a tap on a link opens the link
// and does nothing else to the row.

const rowLinkList = (li) => li.children.find((node) => node.className === "row-links");

/** The channel rows the filters are letting through, by the text of their first message. */
const linkRowTexts = (page, id = "discord-log") =>
  unfiltered(page, id).map((li) => li.messages.map((m) => m.content).join(" / "));

test("Links keeps only the whole rows that hold a link, and URLs only shows each with ONLY its links, one per line", async () => {
  const page = newPage();
  await signIn(page);
  const rows = await showDiscord(page, [
    message({ id: "8300000000000000001", author: "alice", author_is_bot: false, content: "no links here at all" }),
    message({ id: "8300000000000000002", content: "the build log is at https://example.com/log/7 and the diff at [the diff](https://example.org/d/7). Thoughts?" }),
    message({ id: "8300000000000000003", content: "another message without a link" }),
    message({ id: "8300000000000000004", content: "<https://example.com/dash|dashboard>" }),
  ]);
  assert.equal(page.el("search-count").textContent, "", "a count stands with no filter on");
  await showLinks(page);
  assert.deepStrictEqual(unfiltered(page, "discord-log").map((li) => li.getAttribute("data-id")),
    ["8300000000000000002", "8300000000000000004"], "the rows without a link are still shown");
  assert.equal(page.el("search-count").textContent, "2 of 4 loaded", "the count does not say what the filter left");
  const row = rows[1];
  // By default nothing is stripped: the whole message, no link list, and the menu popped open.
  assert.equal(row.getAttribute("data-links-view"), null, "Links stripped the message by default");
  assert.equal(rowLinkList(row), undefined, "Links drew a link list by default");
  assert.ok(row.text().includes("Thoughts?"), "the whole message is not there");
  assert.equal(page.el("link-kinds").hidden, false, "turning Links on did not pop its menu open");
  assert.equal(page.el("links-urls-only").checked, false);
  assert.equal(page.el("links-include-text").disabled, true, "Include link text is live without URLs only");
  assert.equal(page.el("link-kind-chips").hidden, true, "the kinds stand before URLs only");
  await urlsOnly(page);
  assert.equal(row.getAttribute("data-links-view"), "true", "the row does not say it is showing its links");
  // ONLY the links: the list of them stands right after the text, which the stylesheet hides, and
  // holds the links and nothing else, one element per link.
  const list = rowLinkList(row);
  assert.ok(list, "the row grew no list of links");
  const kids = row.children.map((node) => node.className.split(" ")[0]);
  assert.equal(kids[kids.indexOf("body") + 1], "row-links", "the links are not where the text was");
  assert.deepStrictEqual(list.children.map((node) => node.className), ["row-link", "row-link"]);
  assert.deepStrictEqual(listedPairs(row), [["https://example.com/log/7", "https://example.com/log/7"],
    ["https://example.org/d/7", "https://example.org/d/7"]], "URLs only did not write the raw addresses");
  assert.equal(list.text(), "https://example.com/log/7https://example.org/d/7", "the list holds more than the links");
  for (const selector of ['.messages li[data-links-view="true"] > .body', '.messages li[data-links-view="true"] > .summary',
    '.messages li[data-links-view="true"] .fold']) {
    assert.match(cssBlock(selector), /display:\s*none !important/, `${selector} is still drawn beside the links`);
  }
  // One per line, and an address too long for the screen is cut short rather than wrapped or run
  // off the side; the href is whole regardless.
  assert.match(cssBlock(".row-links"), /flex-direction:\s*column/);
  const link = cssBlock(".row-link");
  assert.match(link, /display:\s*block/);
  assert.match(link, /text-overflow:\s*ellipsis/);
  assert.match(link, /white-space:\s*nowrap/);
  assert.match(link, /min-height:\s*2\.75rem/, "a link is not a target a thumb can hit on its own");
  // The row keeps who wrote it and when, so the reader knows where each link came from.
  const meta = row.children.find((node) => node.className === "meta");
  assert.ok(meta && meta.text().includes("ci-bot") && /\d{1,2}:\d{2}/.test(meta.text()), "the row lost its author or its time");

  // Include link text puts a display name that is not the address before it; a bare address stands alone.
  await includeLinkText(page);
  assert.deepStrictEqual(listedPairs(row), [["https://example.com/log/7", "https://example.com/log/7"],
    ["the diff — https://example.org/d/7", "https://example.org/d/7"]]);
  // Off (the menu standing open), every row is back as it was, with no links left in it.
  await page.el("links-filter").click();
  await page.settle();
  assert.equal(unfiltered(page, "discord-log").length, 4);
  for (const li of rows) {
    assert.equal(li.getAttribute("data-links-view"), null, "a row still says it is showing its links");
    assert.equal(rowLinkList(li), undefined, "a row kept its list of links after the filter went");
  }
  assert.equal(page.el("search-count").textContent, "");
});

test("a combined row shows the links of every message in it, once each", async () => {
  const page = newPage();
  await signIn(page);
  const rows = await showDiscord(page, [
    message({ id: "8400000000000000001", content: "first half, see https://example.com/one and", timestamp: "2026-08-19T04:31:00.000Z" }),
    message({ id: "8400000000000000002", content: "the second half: [two](https://example.com/two), https://example.com/one", timestamp: "2026-08-19T04:31:01.000Z" }),
  ]);
  assert.equal(rows.length, 1, "the fixture did not produce one combined row");
  await showLinks(page);
  await urlsOnly(page);
  await includeLinkText(page);
  assert.deepStrictEqual(listedPairs(rows[0]), [["https://example.com/one", "https://example.com/one"],
    ["two — https://example.com/two", "https://example.com/two"]], "a combined row did not show both halves' links, once each");
  // `#262 search-load-older`. Counted in messages: the one row holds two.
  assert.equal(page.el("search-count").textContent, "2 of 2 loaded");
});

test("Links is ANDed with the search text and with Pinned, and the count speaks for all of them", async () => {
  const page = newPage();
  const messages = [
    message({ id: "8500000000000000001", content: "deploy notes: https://example.com/deploy" }),
    message({ id: "8500000000000000002", content: "lunch menu https://example.org/menu" }),
    message({ id: "8500000000000000003", content: "deploy finished, no link" }),
    message({ id: "8500000000000000004", content: "an old pinned link https://example.com/pinned" }),
  ];
  page.pinned.set(messages[3].id, storedPin(messages[3], 1));
  page.pinned.set(messages[2].id, storedPin(messages[2], 2));
  page.servePinsRevision = true;
  page.pinsRevision = 2;
  await signIn(page);
  await showDiscord(page, messages);
  await showLinks(page);
  assert.equal(page.el("search-count").textContent, "3 of 4 loaded");
  // The text narrows the rows with links to the ones about the deploy — matched against the
  // message, not against its address.
  await page.el("search-field").setValue("deploy");
  assert.deepStrictEqual(linkRowTexts(page), ["deploy notes: https://example.com/deploy"],
    "the search text and Links are not both required");
  assert.equal(page.el("search-count").textContent, "1 of 4 loaded");
  await page.el("search-field").setValue("finished");
  assert.deepStrictEqual(linkRowTexts(page), [], "a row with no link matched the search and was shown");
  assert.equal(page.el("search-empty").hidden, false);
  assert.equal(page.el("search-empty").textContent, "None of the loaded messages with a link match that search.");
  await page.el("search-field").setValue("");

  // Pinned and Links: the pins that hold a link.
  await togglePinned(page);
  await page.settle();
  await page.settle();
  assert.deepStrictEqual(linkRowTexts(page, "pinned-log"), ["an old pinned link https://example.com/pinned"],
    "Pinned and Links are not both required");
  assert.equal(page.el("search-count").textContent, "1 of 2 pinned");
  assert.equal(rowLinkList(unfiltered(page, "pinned-log")[0]), undefined, "a pinned message was stripped by default");
  await urlsOnly(page);
  assert.deepStrictEqual(listedPairs(unfiltered(page, "pinned-log")[0]),
    [["https://example.com/pinned", "https://example.com/pinned"]]);
  // ...and when none of the pins holds one, it says that, not that there are no pins.
  await tapPin(page, page.el("pinned-log").children.find((li) => li.getAttribute("data-id") === messages[3].id));
  assert.equal(page.el("search-count").textContent, "0 of 1 pinned");
  assert.equal(page.el("search-empty").hidden, false);
  assert.equal(page.el("search-empty").textContent, "None of this channel's pinned messages has a link.");

  // Closing the bar takes both filters off and puts every row back.
  await page.el("search-toggle").click();
  await page.settle();
  assert.equal(page.el("links-filter").getAttribute("aria-pressed"), "false");
  assert.equal((page.el("pane-discord").hasAttribute("data-pinned-only") ? "true" : "false"), "false");
  assert.equal(unfiltered(page, "discord-log").length, 4, "a filter outlived the bar");
  assert.equal(page.el("search-empty").hidden, true);
});

test("an empty Links view says why, in words that say the list is only what is loaded", async () => {
  const page = newPage();
  await signIn(page);
  await showDiscord(page, backlog(3));
  await showLinks(page);
  assert.deepStrictEqual(unfiltered(page, "discord-log"), []);
  assert.equal(page.el("search-count").textContent, "0 of 3 loaded");
  assert.equal(page.el("search-empty").hidden, false, "a blank list and no word about why");
  assert.equal(page.el("search-empty").textContent, "No links in the messages loaded so far.");
  // A message with a link arriving in a re-read is kept whole, and the sentence goes.
  page.messages = [...backlog(3), message({ id: "8600000000000000001", content: "new: https://example.com/new" })];
  await reReadChannel(page);
  await page.settle();
  assert.deepStrictEqual(linkRowTexts(page), ["new: https://example.com/new"], "a redrawn list came back unfiltered");
  assert.equal(rowLinkList(unfiltered(page, "discord-log")[0]), undefined, "the arriving message was stripped by default");
  await urlsOnly(page);
  assert.deepStrictEqual(listedPairs(unfiltered(page, "discord-log")[0]), [["https://example.com/new", "https://example.com/new"]]);
  assert.equal(page.el("search-empty").hidden, true, "the empty sentence stayed over a link");

  // Over a list that was empty to begin with, the pane says why in its own words, as it does for a search.
  const empty = newPage();
  await signIn(empty);
  await empty.settle();
  await showLinks(empty);
  assert.equal(empty.el("search-empty").hidden, true, "the filter took the blame for an empty page");
  assert.equal(empty.el("empty-state").hidden, false);
});

test("over the call view Links reads the turns, and a turn arriving under it arrives filtered", async () => {
  const page = newPage();
  await signIn(page);
  await startTalking(page);
  assistantSays(page, "the runbook is at https://example.com/runbook.");
  assistantSays(page, "nothing to click in this one");
  await page.settle();
  await showLinks(page);
  assert.equal(unfiltered(page, "transcript").length, 1, "a turn with no link is shown");
  assert.equal(rowLinkList(unfiltered(page, "transcript")[0]), undefined, "a turn was stripped by default");
  await urlsOnly(page);
  await includeLinkText(page);
  assert.deepStrictEqual(unfiltered(page, "transcript").map((li) => listedPairs(li)),
    [[["https://example.com/runbook", "https://example.com/runbook"]]]);
  assert.equal(page.el("search-count").textContent, "1 of 2 loaded");
  assistantSays(page, "and the dashboard: [dashboard](https://example.org/dash)");
  assistantSays(page, "still nothing to click");
  await page.settle();
  assert.deepStrictEqual(unfiltered(page, "transcript").map((li) => listedPairs(li)), [
    [["https://example.com/runbook", "https://example.com/runbook"]],
    [["dashboard — https://example.org/dash", "https://example.org/dash"]],
  ], "a turn arrived unfiltered, or without its link drawn");
});

test("a tap on a link opens it and does nothing else: no fold, no read aloud, no hold", async () => {
  const page = newPage();
  await signIn(page);
  const long = `${"words ".repeat(80)}https://example.com/long-read`;
  const rows = await inReadingMode(page, [
    message({ id: "8700000000000000001", content: long }),
    message({ id: "8700000000000000002", content: "short, with https://example.com/short" }),
  ]);
  await showLinks(page);
  await urlsOnly(page);
  const li = rows[0];
  const anchor = linksOf(li)[0];
  assert.ok(anchor, "the fixture drew no link to tap");
  const folded = li.getAttribute("data-collapsed");
  // The browser hands the row the click, with the link as its target.
  await li.dispatch("click", { target: anchor });
  await page.settle();
  assert.deepEqual(readAloudMessages(page), [], "a tap on a link started reading the message aloud");
  assert.equal(li.getAttribute("data-collapsed"), folded, "a tap on a link folded the row");
  await rows[1].dispatch("click", { target: linksOf(rows[1])[0] });
  await page.settle();
  assert.deepEqual(readAloudMessages(page), [], "a tap on a short row's link read it aloud");
  // A press that starts on a link is the phone's own long press; the row's details do not open.
  await li.dispatch("pointerdown", { pointerId: 1, pointerType: "touch", clientX: 10, clientY: 10, target: anchor });
  assert.equal(page.expireTimers(HOLD_MS), 0, "a press on a link armed the row's details");
  await li.dispatch("pointerup", { pointerId: 1, pointerType: "touch", clientX: 10, clientY: 10, target: anchor });
  // Elsewhere on the row a hold still shows the details, and a tap in reading mode still reads it.
  const meta = li.children.find((node) => node.className === "meta");
  await li.dispatch("pointerdown", { pointerId: 2, pointerType: "touch", clientX: 10, clientY: 10, target: meta });
  assert.equal(page.expireTimers(HOLD_MS), 1, "a press on the row's meta line no longer holds");
  await page.settle();
  await li.dispatch("click", { target: meta });
  await page.settle();
  await li.dispatch("click", { target: meta });
  await page.settle();
  assert.deepEqual(readAloudMessages(page), ["8700000000000000001"], "the row itself can no longer be read aloud");
});

test("under URLs only a tap on the row folds nothing, and the fold chips and summaries stand aside", async () => {
  const page = newPage();
  await signIn(page);
  const rows = await showDiscord(page, [
    message({ id: "8800000000000000001", content: `${"x".repeat(400)} https://example.com/x` }),
  ]);
  assert.equal(page.el("expand-all").hidden, false, "the fixture has nothing to expand");
  await showLinks(page);
  await urlsOnly(page);
  assert.equal(page.el("expand-all").hidden, true, "Expand all offers to open text that is not on screen");
  assert.equal(page.el("collapse-all").hidden, true);
  const li = rows[0];
  const folded = li.getAttribute("data-collapsed");
  await li.dispatch("click", { target: li.children.find((node) => node.className === "meta") });
  assert.equal(li.getAttribute("data-collapsed"), folded, "a tap folded text the row is not showing");
  await page.el("links-filter").click();
  await page.settle();
  assert.equal(page.el("expand-all").hidden, false, "the fold chips did not come back with the text");
});

test("turning Links on keeps the reader's place — the newest line, or the message at the top — and off puts them back where they were", async () => {
  const page = newPage();
  await signIn(page);
  const area = page.el("scroll-area");
  await showDiscord(page, Array.from({ length: 12 }, (_unused, i) =>
    message({ id: String(i + 1), content: i % 3 === 0 ? `${longMessage(`m${i}`)} https://example.com/${i}` : longMessage(`m${i}`) })));
  // On the newest line: Links keeps the reader on it, at the newest link, and off on the newest message.
  await page.el("search-toggle").click();
  await page.settle();
  assert.ok(atBottomOf(area), "the channel did not open at its newest line");
  await page.el("links-filter").click();
  await page.settle();
  assert.ok(atBottomOf(area), "a reader on the newest line was not kept at the newest link");
  await page.el("links-filter").click();
  await page.settle();
  assert.ok(atBottomOf(area), "a reader at the newest link was not put back on the newest line");
  // Up the history, with a message holding a link at the top: it stays where it is on the screen.
  area.scrollTop = 0;
  const top = area.scrollTop;
  const at = rowWithId(page, "1").getBoundingClientRect().top;
  await page.el("links-filter").click();
  await page.settle();
  assert.equal(rowWithId(page, "1").getBoundingClientRect().top, at, "the message at the top moved when Links came on");
  await page.el("links-filter").click();
  await page.settle();
  assert.equal(area.scrollTop, top, "turning the filter off lost the reader's place");
});

/** The kinds, in the order their buttons stand under Links. */
const KINDS = ["pr", "commit", "action", "issue", "file", "other"];
/** The buttons under Links, in the order they stand. */
const KIND_CHIPS = KINDS.map((kind) => `link-kind-${kind}`);
/** What `kindsPressed` reads with every kind on. */
const ALL_ON = KINDS.map(() => "true");
const kindsPressed = (page) => KIND_CHIPS.map((id) => page.el(id).getAttribute("aria-pressed"));
const kindsCounted = (page) => KIND_CHIPS.map((id) => page.el(`${id}-count`).textContent);
const HIDDEN_KINDS_KEY = "vibe-talk.voice.hidden-link-kinds";

/** The rows the filters let through, each as its id and the addresses it shows. */
const shownHrefs = (page, id = "discord-log") => Object.fromEntries(
  unfiltered(page, id).map((li) => [li.getAttribute("data-id"), linkPairs(li).map(([, href]) => href)]));

test("a link's kind is read from its address alone, and every address is of exactly one of the six", async () => {
  const kindOf = GLYPHS.linkKind;
  const cases = {
    pr: [
      `${REPO}/pull/41`, `${REPO}/pull/41/`, `${REPO}/pull/41/files`, `${REPO}/pull/41/checks`,
      // The pull request's own list of commits is the pull request; one commit in it is not (below).
      `${REPO}/pull/41/commits`,
      `${REPO}/pull/41#discussion_r1234567`, `${REPO}/pull/41?w=1`, `${REPO}/pull/41/files#diff-0a1b2c`,
      `${REPO}/pull/41.diff`, `${REPO}/pulls`, `${REPO}/pulls?q=is%3Aopen`,
      // The host in any case, with or without www, over http too.
      "https://www.github.com/example/project/pull/7", "https://GitHub.com/example/project/pull/7",
      "HTTP://WWW.GITHUB.COM/example/project/pull/7", "http://github.com/example/project/pull/7",
    ],
    commit: [
      `${REPO}/commit/abc1234`, `${REPO}/commit/0123456789abcdef0123456789abcdef01234567`,
      `${REPO}/commit/ABC1234DEF`, `${REPO}/commit/abc1234.patch`, `${REPO}/commit/abc1234/`,
      `${REPO}/commit/abc1234#diff-9f8e7d`, `${REPO}/commit/abc1234?diff=split`,
      `${REPO}/commits`, `${REPO}/commits/main`, `${REPO}/commits/abc1234`,
      // THE EDGE: one commit seen from its pull request is a commit, not the pull request.
      `${REPO}/pull/41/commits/abc1234def`, `${REPO}/pull/41/commits/abc1234def?diff=unified#r1`,
      `${REPO}/compare/main...feature`, `${REPO}/compare/v1.0...v1.1`,
      "https://www.github.com/example/project/commit/abc1234",
    ],
    action: [
      `${REPO}/actions`, `${REPO}/actions/`, `${REPO}/actions/runs/123456`,
      `${REPO}/actions/runs/123456/job/789`, `${REPO}/actions/workflows/ci.yml`,
      `${REPO}/actions/runs/123456?pr=41#step:4:12`,
      // A check run, and the checks of a commit's suite.
      `${REPO}/runs/987654`, `${REPO}/runs/987654?check_suite_focus=true`, `${REPO}/checks`, `${REPO}/checks?sha=abc1234`,
      "https://GITHUB.com/example/project/actions/runs/5",
    ],
    // `#266 link-filter-kinds`. An issue, a comment on one, a new one, and the lists of them.
    issue: [
      `${REPO}/issues/7`, `${REPO}/issues/7/`, `${REPO}/issues/7#issuecomment-1234567`,
      `${REPO}/issues`, `${REPO}/issues?q=is%3Aopen+label%3Abug`, `${REPO}/issues/new`,
      `${REPO}/issues/new?template=bug.md`,
      // A keyword in the query is not the path: this is the issue.
      `${REPO}/issues/7?ref=pull/41`,
      "https://www.github.com/example/project/issues/7", "HTTP://GITHUB.COM/example/project/issues/7",
    ],
    // ...and a file or a folder of the code, at a branch, a tag or a commit, as GitHub shows it and as
    // it serves it raw.
    file: [
      `${REPO}/blob/main/README.md`, `${REPO}/blob/main/src/lib.rs#L10-L20`,
      `${REPO}/blob/abc1234def/docs/design.md?plain=1`,
      // A keyword in the fragment is not the path either.
      `${REPO}/blob/main/notes.md#pull/41`,
      `${REPO}/tree/main`, `${REPO}/tree/main/docs`, `${REPO}/tree/v1.0/`,
      `${REPO}/raw/main/data.csv`, `${REPO}/blame/main/src/lib.rs#L4`,
      "https://www.github.com/example/project/blob/main/README.md",
      "https://raw.githubusercontent.com/example/project/main/README.md",
      "https://RAW.githubusercontent.com/example/project/abc1234/src/lib.rs",
    ],
    // THE CATCH-ALL: every address no kind above claims. These are the documents.
    other: [
      // GitHub, but none of the five.
      `${REPO}/wiki/Home`, `${REPO}/releases/tag/v1.0`, `${REPO}/releases`, `${REPO}/discussions/3`,
      `${REPO}/labels`, REPO, `${REPO}/`,
      "https://github.com/example", "https://github.com/", "https://github.com",
      // A keyword where an owner or a repository stands is that owner or repository.
      "https://github.com/pulls", "https://github.com/issues", "https://github.com/actions/checkout",
      "https://github.com/example/actions", "https://github.com/example/issues",
      // Not what the path says it is: too short, not hex, no number, no commit, no ref, or a capital.
      `${REPO}/commit/abc12`, `${REPO}/commit/xyz1234`, `${REPO}/commit`, `${REPO}/pull/new/feature`,
      `${REPO}/pull`, `${REPO}/runs/latest`, `${REPO}/Pull/41`, `${REPO}/Issues/7`, `${REPO}/blob`,
      `${REPO}/tree/`, `${REPO}/Blob/main/README.md`,
      // A raw file host's address that is not a file, and a host that merely begins with it.
      "https://raw.githubusercontent.com/example/project", "https://raw.githubusercontent.com/",
      "https://raw.githubusercontent.com.example.com/example/project/main/README.md",
      // Other hosts, however much they look like it.
      "https://example.com/example/project/pull/41", "https://github.com.example.com/example/project/pull/41",
      "https://notgithub.com/example/project/pull/41", "https://api.github.com/repos/example/project/pulls/41",
      "https://docs.github.com/en/actions", "https://pages.example.com/project/",
      "https://gitlab.example.com/example/project/-/merge_requests/4",
      "https://gitlab.example.com/example/project/-/issues/4",
      `https://example.com/redirect?to=${REPO}/pull/41`, "https://example.com/docs/design.html",
      // And what is not an address at all still has a kind: nothing is left out of the six.
      "", "not an address",
    ],
  };
  const kinds = Array.from(PRESENT_ROWS.LINK_KINDS, ({ kind }) => kind);
  assert.deepStrictEqual(kinds, KINDS, "the kinds are not the six, in the order the owner named them");
  assert.deepStrictEqual(Object.keys(cases), KINDS);
  // Each address is listed once, so none is expected of two kinds...
  const listed = Object.values(cases).flat();
  assert.equal(new Set(listed).size, listed.length, "an address is listed under two kinds");
  // ...and each is read as exactly the kind it is listed under: one of the six, never none.
  for (const [kind, addresses] of Object.entries(cases)) {
    assert.ok(addresses.length >= 8, `${kind} is tried on too few forms`);
    for (const address of addresses) {
      const read = kindOf(address);
      assert.ok(kinds.includes(read), `${address} is of no kind: ${read}`);
      assert.equal(read, kind, `${address} is not read as ${kind}`);
    }
  }

  // THE CONTROL: with the pull request's commits read as the pull request, this tells them apart.
  // The classifier is a module (`#624 voice-page-modularity`): its controls patch its source.
  const LINKS = "src/foundation/links.ts";
  const control = (await moduleForTests("src/foundation/index.ts", { overlays: [{ file: LINKS,
    find: '      return second === "commits" && COMMIT_ID.test(third) ? "commit" : "pr";', replace: '      return "pr";' }] })).linkKind;
  assert.equal(control(`${REPO}/pull/41/commits/abc1234def`), "pr", "the test cannot see the pull request's commit");
  // ...and with the catch-all taken away, an address no kind claims is of none, which this sees.
  const unclaimed = (await moduleForTests("src/foundation/index.ts", { overlays: [{ file: LINKS,
    find: '  if (!found) return "other";', replace: '  if (!found) return null;' }] })).linkKind;
  assert.equal(unclaimed("https://example.com/docs/design.html"), null, "the test cannot see a link left out of every kind");
});

test("the Links menu pops open with its checkboxes, and PRs, Commits, Actions, Issues, Files and Other stand under URLs only, all on, and go with it", async () => {
  // Markup: a group of six toggles in the bar, after the glass, so it stands between none of the
  // filters on the bar's line; web/voice.css hangs it under Links.
  assertMarkupContains("search-float", "link-kinds");
  const bar = HTML_CODE.slice(HTML_CODE.indexOf('id="search-float"'));
  const at = (id) => bar.indexOf(`id="${id}"`);
  assert.ok(at("search-toggle") < at("link-kinds"), "the kinds stand between the filters on the bar");
  const group = bar.slice(at("link-kinds"), bar.indexOf("</div>", at("link-kinds")));
  assert.match(group, /role="group"/);
  assert.match(group, /aria-label="Link filter options"/);
  assert.match(group, /hidden>/, "the menu is served on screen");
  // The checkboxes first, the dependent one disabled, then the kinds in their own (hidden) row;
  // Other is of every host, so that row is not only GitHub's. The old URL chip is gone.
  assert.ok(!HTML_CODE.includes('id="link-raw"'), "the old URL chip is still served");
  assert.match(group, /<input id="links-urls-only" type="checkbox" \/>URLs only/);
  assert.match(group, /<input id="links-include-text" type="checkbox" disabled \/>Include link text/);
  assert.ok(group.indexOf('id="links-urls-only"') < group.indexOf('id="links-include-text"') &&
    group.indexOf('id="links-include-text"') < group.indexOf('id="link-kind-chips"'), "the menu is not checkboxes, then kinds");
  assert.match(group, /id="link-kind-chips" role="group" aria-label="Kinds of link to show" hidden/);
  const buttons = [...group.matchAll(/<button ([^>]*)>([^<]*)</g)];
  assert.deepStrictEqual(buttons.map((b) => b[2]), ["PRs", "Commits", "Actions", "Issues", "Files", "Other"],
    "the kinds are not named as the owner named them, in his order");
  assert.deepStrictEqual(buttons.map((b) => /id="([^"]+)"/.exec(b[1])[1]), KIND_CHIPS);
  for (const [, attributes] of buttons) {
    assert.match(attributes, /class="link-kind"/);
    assert.match(attributes, /type="button"/);
    assert.match(attributes, /aria-pressed="true"/, "a kind is served off");
    assert.match(attributes, /title="Show links to /);
  }
  // Each a whole 44px-tall target at least as wide, hung below the bar and under Links — over the
  // call view too, where Pinned is not on the bar — and on and off drawn differently, off struck through.
  const kind = cssBlock(".link-kind");
  assert.match(kind, /min-width: var\(--toggle-hit\)/);
  assert.match(kind, /height: var\(--toggle-hit\)/);
  const row = cssBlock("#link-kinds");
  assert.match(row, /position: absolute/);
  assert.match(row, /top: calc\(100% \+ 1px \+ var\(--kinds-gap\)\)/, "the kinds are not below the bar");
  assert.match(row, /right: var\(--links-mid\)/);
  assert.match(row, /transform: translateX\(min\(50%, var\(--links-mid\)\)\)/, "the kinds are not centred under Links, or not kept to the bar's end");
  assert.match(row, /--links-mid: calc\(2px \+ var\(--search-disc\) \+ var\(--glass-clear\) \+ var\(--bar-gap\) \+ 1\.5 \* var\(--toggle-hit\) \+ 4.5rem\)/, "the kinds are not centred under Links");
  // `#266 link-filter-kinds`. Six are wider than a phone: never wider than the bar, the row scrolls
  // sideways inside it, no button squeezed narrower than its words, and with no scrollbar to make it
  // taller than the room the list leaves it. A focus ring is drawn inside the button the row clips.
  assert.match(row, /max-width: 100%/, "the menu can be wider than the bar, and so than a phone");
  assert.match(row, /flex-direction: column/, "the menu does not stack its checkboxes over the kinds");
  const chips = cssBlock("#link-kind-chips");
  assert.match(chips, /max-width: 100%/, "the kinds can be wider than the bar, and so than a phone");
  assert.match(chips, /overflow-x: auto/, "the kinds wider than the bar cannot be scrolled to");
  assert.match(chips, /scrollbar-width: none/);
  assert.match(cssBlock("#link-kind-chips::-webkit-scrollbar"), /display: none/);
  assert.match(cssBlock("#link-kind-chips[hidden]"), /display: none/, "hidden kinds are drawn anyway");
  assert.match(kind, /flex: 0 0 auto/, "a kind can be squeezed narrower than its words");
  assert.match(cssBlock(".link-kind:focus-visible"), /outline-offset: -2px/, "the focus ring is drawn where the row clips it");
  assert.match(cssBlock("#labels-button[hidden] ~ #link-kinds"),
    /--links-mid: calc\(2px \+ var\(--search-disc\) \+ var\(--glass-clear\) \+ var\(--bar-gap\) \+ 0\.5 \* var\(--toggle-hit\)\)/,
    "over the call view the kinds are placed as if Pinned were beside Links");
  assert.match(cssBlock("#screen-main[data-searching] #search-float"), /padding: 3px 2px 3px 3px;/,
    "the bar's right padding is not the 2px --links-mid counts from");
  assert.match(cssBlock('.link-kind[aria-pressed="true"]::before'), /border-color: var\(--accent\)/);
  assert.match(cssBlock('.link-kind[aria-pressed="false"]'), /text-decoration: line-through/, "off is told apart by colour alone");
  // ...and the list STARTS below them, its top edge at their foot and the room at its head given back,
  // so that no row, scrolled, is drawn under them: `#620 link-url-chip`, where the owner saw a line's
  // letters between the pills when the list only made room at its head.
  const below = cssBlock("#screen-main[data-searching][data-link-kinds] #scroll-area");
  // `#3506`: the stack the sheet prices once — the bar as tall as it is,
  // the menu as it stands, the hung discs — rather than the one row of
  // pills this menu replaced, which left the list under its checkboxes.
  assert.match(below, /--hang-foot: calc\(var\(--float-line\) \+ var\(--search-bar\) \/ 2 \+ var\(--search-bar-extra\) \+ var\(--search-kinds-room\) \+ var\(--search-disc-room\)\)/,
    "the list's top is not the kinds' foot");
  assert.match(below, /margin-top: var\(--hang-foot\)/, "the list does not start below the kinds, so rows scroll under them");
  assert.match(below, /padding-top: 0\.35rem/, "the room at the list's head is not given back, so every row moves");
  assert.match(below, /mask-image: linear-gradient\(to bottom, transparent 0, #000 0\.35rem\)/,
    "the fade under the header reaches into the first row");

  const page = newPage();
  await signIn(page);
  await showDiscord(page, backlog(2));
  const kinds = page.el("link-kinds");
  const room = () => page.el("screen-main").hasAttribute("data-link-kinds");
  assert.equal(kinds.hidden, true);
  await page.el("search-toggle").click();
  assert.equal(kinds.hidden, true, "the kinds are up before Links is on");
  await page.el("links-filter").click();
  await page.settle();
  assert.equal(kinds.hidden, false, "Links came on without its menu");
  assert.equal(room(), true, "the list made no room for the menu");
  assert.equal(page.el("links-filter").getAttribute("aria-expanded"), "true");
  assert.equal(page.el("link-kind-chips").hidden, true, "the kinds gate whole messages before URLs only");
  assert.equal(page.el("links-include-text").disabled, true);
  await urlsOnly(page);
  assert.equal(page.el("link-kind-chips").hidden, false, "URLs only did not bring the kinds up");
  assert.equal(page.el("screen-main").getAttribute("data-link-kinds"), "chips",
    "the room under the bar doesn't know the chips stand");
  assert.equal(page.el("links-include-text").disabled, false);
  assert.deepStrictEqual(kindsPressed(page), ALL_ON, "with nothing kept, a kind starts off");
  // Off with Links (the menu standing open).
  await page.el("links-filter").click();
  await page.settle();
  assert.equal(kinds.hidden, true, "the kinds outlived Links");
  assert.equal(room(), false, "the list kept room for kinds that are gone");
  // Over the call view, with Links.
  await page.el("links-filter").click();
  await cycleView(page);
  await page.settle();
  assert.equal(kinds.hidden, false, "the menu is not over the call view, where Links is");
  assert.equal(page.el("links-urls-only").checked, false, "turning Links on again kept URLs only");
  await urlsOnly(page);
  assert.equal(page.el("link-kind-chips").hidden, false, "the kinds are not over the call view");
  await cycleView(page);
  await page.settle();
  // Off with the bar, by the glass and by Escape.
  await page.el("search-toggle").click();
  await page.settle();
  assert.equal(kinds.hidden, true, "the kinds outlived the bar");
  assert.equal(room(), false);
  await showLinks(page);
  assert.equal(kinds.hidden, false);
  await page.el("search-field").dispatch("keydown", { key: "Escape" });
  await page.settle();
  assert.equal(kinds.hidden, true, "Escape left the kinds up");
  // And not on a screen that has no bar: Settings, with Links on behind it.
  await showLinks(page);
  await page.el("open-settings").click();
  assert.equal(kinds.hidden, true, "the kinds float over Settings");
  await page.el("close-settings").click();
  assert.equal(kinds.hidden, page.el("links-filter").hidden, "the kinds and Links disagree on the way back");
});

test("a kind turned off takes its links out of each row, and a row with none left goes", async () => {
  const contents = [
    `review please: ${REPO}/pull/41 and the design note https://example.com/docs/design.html`,
    `CI failed at ${REPO}/actions/runs/123456/job/789 on [abc1234](${REPO}/commit/abc1234def)`,
    "the guide: https://example.org/guide",
    "nothing to open here",
    // Named in Markdown, read by its ADDRESS: "the fix" is a pull request, "PR 41" a document.
    `[the fix](${REPO}/pull/42/files) and [PR 41](https://example.com/notes/pr-41)`,
    `filed as ${REPO}/issues/7`,
  ];
  const run = async (script) => {
    const page = newPage(new Map(), script);
    await signIn(page);
    await showDiscord(page, contents.map((content, i) => message({ id: `86000000000000000${i}`, content })));
    await showLinks(page);
    await urlsOnly(page);
    await includeLinkText(page);
    return page;
  };
  const page = await run(SCRIPT);
  const all = {
    "860000000000000000": [`${REPO}/pull/41`, "https://example.com/docs/design.html"],
    "860000000000000001": [`${REPO}/actions/runs/123456/job/789`, `${REPO}/commit/abc1234def`],
    "860000000000000002": ["https://example.org/guide"],
    "860000000000000004": [`${REPO}/pull/42/files`, "https://example.com/notes/pr-41"],
    "860000000000000005": [`${REPO}/issues/7`],
  };
  assert.deepStrictEqual(shownHrefs(page), all, "with every kind on, a link is missing");
  assert.equal(page.el("search-count").textContent, "5 of 6 loaded");
  // Two pull requests, a commit, a run, the issue, no file, and three documents: Other's.
  assert.deepStrictEqual(kindsCounted(page), ["2", "1", "1", "1", "", "3"], "a kind's button does not say how many links it holds");

  // PRs off: out of both rows that hold one, and each row keeps the rest — named as it was.
  await tapKind(page, "pr");
  assert.deepStrictEqual(kindsPressed(page), ["false", "true", "true", "true", "true", "true"]);
  assert.deepStrictEqual(shownHrefs(page), {
    ...all,
    "860000000000000000": ["https://example.com/docs/design.html"],
    "860000000000000004": ["https://example.com/notes/pr-41"],
  }, "PRs off did not take the pull requests, and only them, out of their rows");
  const named = unfiltered(page, "discord-log").find((li) => li.getAttribute("data-id") === "860000000000000004");
  assert.deepStrictEqual(listedPairs(named), [["PR 41 — https://example.com/notes/pr-41", "https://example.com/notes/pr-41"]],
    "a link was hidden for its NAME, or lost it");
  assert.equal(page.el("search-count").textContent, "5 of 6 loaded", "a row with links left went");
  // The number on a button is what it holds whether it is on or off, so a reader can see what
  // turning it back on would bring.
  assert.deepStrictEqual(kindsCounted(page), ["2", "1", "1", "1", "", "3"]);

  // Actions off too: the row of a run and a commit keeps the commit.
  await tapKind(page, "action");
  assert.deepStrictEqual(shownHrefs(page)["860000000000000001"], [`${REPO}/commit/abc1234def`]);
  // Commits off as well: that row has nothing left, and goes; the documents and the issue stay.
  await tapKind(page, "commit");
  assert.deepStrictEqual(shownHrefs(page), {
    "860000000000000000": ["https://example.com/docs/design.html"],
    "860000000000000002": ["https://example.org/guide"],
    "860000000000000004": ["https://example.com/notes/pr-41"],
    "860000000000000005": [`${REPO}/issues/7`],
  }, "a row whose links are all hidden is still shown, or a document went with them");
  assert.equal(page.el("search-count").textContent, "4 of 6 loaded", "the count speaks for rows the kinds took away");
  assert.equal(page.el("search-empty").hidden, true);
  const gone = page.el("discord-log").children.find((li) => li.getAttribute("data-id") === "860000000000000001");
  assert.equal(gone.hasClass("search-hidden"), true);
  assert.equal(gone.getAttribute("data-links-view"), null, "a row with nothing to show still says it shows its links");

  // Every kind back on: every link is back, where it was.
  for (const kind of ["pr", "commit", "action"]) await tapKind(page, kind);
  assert.deepStrictEqual(shownHrefs(page), all, "turning the kinds back on did not bring every link back");
  // ...and Links off gives every row its text back, whatever the kinds were.
  await tapKind(page, "pr");
  await page.el("links-filter").click();
  await page.settle();
  assert.equal(unfiltered(page, "discord-log").length, 6);
  assert.ok(page.el("discord-log").children.every((li) => rowLinkList(li) === undefined), "a row kept its links");

  // THE CONTROL: a list drawn without asking which kinds are hidden fails the first step above.
  const control = await run(await brokenModule([{ file: "src/view/channel/rowlinks.ts",
    find: "      const shown = drawn.links.filter((link) => !linkKinds.hidden().has(link.kind));", replace: "      const shown = drawn.links;" }]));
  await tapKind(control, "pr");
  assert.deepStrictEqual(shownHrefs(control)["860000000000000000"], [`${REPO}/pull/41`, "https://example.com/docs/design.html"],
    "the test cannot tell a hidden pull request from a shown one");
});

test("Issues, Files and Other take every link the first three do not: the six numbers add up to every link, and each kind alone shows its own", async () => {
  // `#266 link-filter-kinds`. The owner: "together that should be all of them", and "Other is the
  // catch all". Every link of this channel by the kind it is, and the messages that hold them.
  const byKind = {
    pr: [`${REPO}/pull/41`, `${REPO}/pull/42/files`],
    commit: [`${REPO}/commit/abc1234def`, `${REPO}/compare/main...feature`],
    action: [`${REPO}/actions/runs/123456`],
    issue: [`${REPO}/issues/7`, `${REPO}/issues/8#issuecomment-99`, `${REPO}/issues/new`],
    file: [`${REPO}/blob/main/README.md`, `${REPO}/tree/main/docs`, "https://raw.githubusercontent.com/example/project/main/data.csv"],
    other: ["https://example.com/docs/design.html", `${REPO}/wiki/Home`, `${REPO}/releases/tag/v1.0`, "https://example.org/guide"],
  };
  const contents = [
    `review ${REPO}/pull/41 against the design https://example.com/docs/design.html`,
    `filed ${REPO}/issues/7 and ${REPO}/issues/8#issuecomment-99 and see [the readme](${REPO}/blob/main/README.md)`,
    `landed [abc1234](${REPO}/commit/abc1234def) in ${REPO}/compare/main...feature by ${REPO}/actions/runs/123456 today`,
    `the docs are in ${REPO}/tree/main/docs and the data at https://raw.githubusercontent.com/example/project/main/data.csv now`,
    `notes in ${REPO}/wiki/Home and ${REPO}/releases/tag/v1.0 and https://example.org/guide today`,
    `open one at ${REPO}/issues/new once [the fix](${REPO}/pull/42/files) lands`,
    "nothing to open here",
  ];
  const run = async (script) => {
    const page = newPage(new Map(), script);
    await signIn(page);
    await showDiscord(page, contents.map((content, i) => message({ id: `86100000000000000${i}`, content })));
    await showLinks(page);
    await urlsOnly(page);
    return page;
  };
  const sorted = (list) => [...list].sort();
  const shownLinks = (page) => Object.values(shownHrefs(page)).flat();
  const added = (counts) => counts.reduce((sum, count) => sum + Number(count || 0), 0);
  /** Turn on exactly the kinds in `on`, by taps on the buttons that differ. */
  const showOnly = async (page, on) => {
    for (const kind of KINDS) {
      if ((page.el(`link-kind-${kind}`).getAttribute("aria-pressed") === "true") !== on.includes(kind)) await tapKind(page, kind);
    }
  };

  const page = await run(SCRIPT);
  const every = Object.values(byKind).flat();
  assert.deepStrictEqual(sorted(shownLinks(page)), sorted(every), "with every kind on, a link is missing or doubled");
  // Each kind's number is its own links, and together they are every link on screen.
  assert.deepStrictEqual(kindsCounted(page), KINDS.map((kind) => String(byKind[kind].length)));
  assert.equal(added(kindsCounted(page)), shownLinks(page).length, "the kinds' numbers do not add up to the links shown");
  assert.equal(page.el("search-count").textContent, "6 of 7 loaded");

  // Each kind alone shows exactly its own links, and the six between them show every link once.
  const seen = [];
  for (const kind of KINDS) {
    await showOnly(page, [kind]);
    assert.deepStrictEqual(sorted(shownLinks(page)), sorted(byKind[kind]), `${kind} alone does not show its own links, and only them`);
    seen.push(...shownLinks(page));
    // The numbers are what each kind holds whether it is on or off.
    assert.deepStrictEqual(kindsCounted(page), KINDS.map((one) => String(byKind[one].length)));
  }
  assert.deepStrictEqual(sorted(seen), sorted(every), "a link is in two kinds, or in none");

  // OTHER IS THE CATCH-ALL: with the other five off, what is left is the documents, every one.
  await showOnly(page, ["other"]);
  assert.deepStrictEqual(shownHrefs(page), {
    "861000000000000000": ["https://example.com/docs/design.html"],
    "861000000000000004": [`${REPO}/wiki/Home`, `${REPO}/releases/tag/v1.0`, "https://example.org/guide"],
  }, "Other does not show the leftovers");
  assert.equal(page.el("search-count").textContent, "2 of 7 loaded");
  // Every kind off: nothing left, and the sentence names all six — Other as a plural like the rest.
  await tapKind(page, "other");
  assert.equal(page.el("search-count").textContent, "0 of 7 loaded");
  assert.equal(page.el("search-empty").textContent,
    "No links left once PRs, Commits, Actions, Issues, Files and Other links are hidden — turn them back on under the Links button.");
  // Every kind but Other: the row of documents alone goes, and a row with a document and more keeps the rest.
  await showOnly(page, ["pr", "commit", "action", "issue", "file"]);
  assert.equal(page.el("search-empty").hidden, true);
  assert.equal(page.el("search-count").textContent, "5 of 7 loaded");
  assert.deepStrictEqual(shownHrefs(page)["861000000000000000"], [`${REPO}/pull/41`]);

  // A kind with no link in view: its button is a plain word, turning it off takes nothing away, and
  // an emptied list does not name it.
  const sparse = newPage();
  await signIn(sparse);
  await showDiscord(sparse, [
    message({ id: "8610000000000000101", content: `review ${REPO}/pull/41` }),
    message({ id: "8610000000000000102", content: "the design https://example.com/docs/design.html" }),
  ]);
  await showLinks(sparse);
  await urlsOnly(sparse);
  assert.deepStrictEqual(kindsCounted(sparse), ["1", "", "", "", "", "1"]);
  const before = shownHrefs(sparse);
  await tapKind(sparse, "file");
  assert.equal(sparse.el("link-kind-file").getAttribute("aria-pressed"), "false");
  assert.deepStrictEqual(shownHrefs(sparse), before, "a kind with no link took something away");
  assert.equal(sparse.el("search-count").textContent, "2 of 2 loaded");
  await tapKind(sparse, "pr");
  await tapKind(sparse, "other");
  assert.equal(sparse.el("search-empty").textContent,
    "No links left once PRs and Other links are hidden — turn them back on under the Links button.",
    "the sentence named a kind that hid nothing, or not the ones that did");
  // Other back on: the leftover is back, and only it.
  await tapKind(sparse, "other");
  assert.deepStrictEqual(shownHrefs(sparse), { "8610000000000000102": ["https://example.com/docs/design.html"] });
  assert.equal(sparse.el("search-empty").hidden, true);

  // THE CONTROL: with the catch-all gone, a link on another host is of no kind — no number counts it,
  // and no button hides it — which this test sees.
  const control = await run(await brokenModule([
    { file: "src/foundation/links.ts", find: '  if (!found) return "other";', replace: "  if (!found) return null;" }]));
  assert.notEqual(added(kindsCounted(control)), shownLinks(control).length, "the test cannot see a link no kind counts");
  await showOnly(control, []);
  assert.notEqual(control.el("search-count").textContent, "0 of 7 loaded", "the test cannot see a link no button hides");
});

test("with every link of a hidden kind, the list says which kinds hid them and how to bring them back", async () => {
  const page = newPage();
  await signIn(page);
  const loaded = [
    message({ id: "8700000000000000101", content: `deploy: ${REPO}/pull/41` }),
    message({ id: "8700000000000000102", content: `deploy: ${REPO}/commit/abc1234` }),
    message({ id: "8700000000000000103", content: `lunch: ${REPO}/pull/43` }),
    message({ id: "8700000000000000104", content: "no link" }),
  ];
  await showDiscord(page, loaded);
  await showLinks(page);
  await urlsOnly(page);
  await tapKind(page, "pr");
  assert.equal(page.el("search-count").textContent, "1 of 4 loaded");
  assert.equal(page.el("search-empty").hidden, true);
  // A URL term that matches only a row whose link is hidden ("lunch", in the body alone, matches
  // nothing under URLs only): the search found it, the kinds hid it.
  await page.el("search-field").setValue("pull/43");
  assert.equal(page.el("search-count").textContent, "0 of 4 loaded");
  assert.equal(page.el("search-empty").hidden, false, "a blank list and no word about why");
  assert.equal(page.el("search-empty").textContent, "None of the loaded messages with a link match that search once PRs are hidden.");
  // The numbers on the buttons follow the text: only what it matched.
  assert.deepStrictEqual(kindsCounted(page), ["1", "", "", "", "", ""], "the buttons count links the text did not match");
  // Text that matches no row with a link at all says so, as it did before the kinds.
  await page.el("search-field").setValue("no link");
  assert.equal(page.el("search-empty").textContent, "None of the loaded messages with a link match that search.");
  await page.el("search-field").setValue("");
  assert.deepStrictEqual(kindsCounted(page), ["2", "1", "", "", "", ""]);

  // Every link's kind off: no links left, which kinds did it, and where the way back is.
  await tapKind(page, "commit");
  assert.equal(page.el("search-count").textContent, "0 of 4 loaded");
  assert.equal(page.el("search-empty").hidden, false);
  const twoKinds = "No links left once PRs and Commits are hidden — turn them back on under the Links button.";
  assert.equal(page.el("search-empty").textContent, twoKinds);
  // Actions off as well took nothing away — none is loaded — so the sentence does not blame them.
  await tapKind(page, "action");
  assert.equal(page.el("search-empty").textContent, twoKinds, "a kind that hid nothing was named");
  // A run arriving in a re-read arrives hidden, and now all three did it.
  page.messages = [...loaded, message({ id: "8700000000000000105", content: `a run: ${REPO}/actions/runs/5` })];
  await reReadChannel(page);
  await page.settle();
  assert.equal(page.el("search-count").textContent, "0 of 5 loaded", "a run arrived past a hidden kind");
  assert.equal(page.el("search-empty").textContent,
    "No links left once PRs, Commits and Actions are hidden — turn them back on under the Links button.");
  // One back on, and the rows it holds are back, the sentence gone.
  await tapKind(page, "pr");
  assert.deepStrictEqual(Object.keys(shownHrefs(page)), ["8700000000000000101", "8700000000000000103"]);
  assert.equal(page.el("search-empty").hidden, true, "the empty sentence stayed over links");
  // With no link loaded at all, it is still that, and not the kinds.
  const bare = newPage();
  await signIn(bare);
  await showDiscord(bare, backlog(2));
  await showLinks(bare);
  await urlsOnly(bare);
  await tapKind(bare, "pr");
  assert.equal(bare.el("search-empty").textContent, "No links in the messages loaded so far.");
  // A message's links past what a button prints say so with a plus.
  const busy = newPage();
  await signIn(busy);
  await showDiscord(busy, [message({ content: Array.from({ length: 120 }, (_unused, n) => `${REPO}/pull/${n + 1}`).join(" ") })]);
  await showLinks(busy);
  await urlsOnly(busy);
  assert.deepStrictEqual(kindsCounted(busy), [`${sourceConstant("LINK_KIND_COUNT_MAX")}+`, "", "", "", "", ""]);
});

test("the kinds are ANDed with the text and with Pinned, and over Pinned the empty list names them too", async () => {
  const page = newPage();
  const messages = [
    message({ id: "8800000000000000201", content: `deploy notes https://example.com/deploy and ${REPO}/pull/41` }),
    message({ id: "8800000000000000202", content: `deploy run ${REPO}/actions/runs/9` }),
    message({ id: "8800000000000000203", content: `pinned run ${REPO}/actions/runs/10` }),
    message({ id: "8800000000000000204", content: "pinned doc https://example.org/pinned" }),
  ];
  page.pinned.set(messages[2].id, storedPin(messages[2], 1));
  page.pinned.set(messages[3].id, storedPin(messages[3], 2));
  page.servePinsRevision = true;
  page.pinsRevision = 2;
  await signIn(page);
  await showDiscord(page, messages);
  await showLinks(page);
  await urlsOnly(page);
  await tapKind(page, "action");
  // Text AND Links AND the kinds, the words read in the URLs: every row holding a github address,
  // less the ones whose only link is a run (the deploy run and the pinned run).
  await page.el("search-field").setValue("github");
  assert.deepStrictEqual(shownHrefs(page), { "8800000000000000201": ["https://example.com/deploy", `${REPO}/pull/41`] });
  assert.equal(page.el("search-count").textContent, "1 of 4 loaded");
  await page.el("search-field").setValue("");

  // Pinned AND Links AND the kinds: the pins with a link left.
  await togglePinned(page);
  await page.settle();
  await page.settle();
  assert.deepStrictEqual(shownHrefs(page, "pinned-log"), { "8800000000000000204": ["https://example.org/pinned"] },
    "Pinned, Links and the kinds are not all required");
  assert.equal(page.el("search-count").textContent, "1 of 2 pinned");
  assert.equal(page.el("link-kinds").hidden, false, "the kinds went with Pinned");
  // A pin whose link is the hidden kind: the sentence says that, not that no pin has a link.
  await tapPin(page, page.el("pinned-log").children.find((li) => li.getAttribute("data-id") === messages[3].id));
  assert.equal(page.el("search-count").textContent, "0 of 1 pinned");
  assert.equal(page.el("search-empty").hidden, false);
  assert.equal(page.el("search-empty").textContent,
    "None of this channel's pinned messages has a link left once Actions are hidden — turn them back on under the Links button.");
  await page.el("search-field").setValue("runs");
  assert.equal(page.el("search-empty").textContent,
    "None of this channel's pinned messages has a link left once Actions are hidden — turn them back on under the Links button.");
  await tapKind(page, "action");
  assert.deepStrictEqual(shownHrefs(page, "pinned-log"), { "8800000000000000203": [`${REPO}/actions/runs/10`] });
  assert.equal(page.el("search-empty").hidden, true);
});

test("the kinds turned off are kept on this device, and with nothing kept every kind is on", async () => {
  const page = newPage();
  await signIn(page);
  const contents = [`a pull request ${REPO}/pull/41`, `a commit ${REPO}/commit/abc1234`, "a document https://example.com/doc"];
  const channel = () => contents.map((content, i) => message({ id: `890000000000000000${i}`, content }));
  await showDiscord(page, channel());
  await showLinks(page);
  await urlsOnly(page);
  assert.equal(page.storage.has(HIDDEN_KINDS_KEY), false, "a choice was kept that nobody made");
  await tapKind(page, "pr");
  await tapKind(page, "commit");
  assert.equal(page.storage.get(HIDDEN_KINDS_KEY), '["pr","commit"]', "the choice was not kept");
  await tapKind(page, "commit");
  assert.equal(page.storage.get(HIDDEN_KINDS_KEY), '["pr"]');

  // A reload: the bar is closed, as every reload leaves it; Links on again finds PRs still off.
  const again = reloadWith(page.storage, channel());
  await signIn(again);
  await reopenedChannel(again);
  assert.equal(again.el("link-kinds").hidden, true, "the kinds came back without Links");
  await showLinks(again);
  assert.deepStrictEqual(kindsPressed(again), ["false", "true", "true", "true", "true", "true"], "PRs came back on by itself");
  assert.equal(unfiltered(again, "discord-log").length, 3, "a kept hidden kind gated a whole message by default");
  await urlsOnly(again);
  assert.deepStrictEqual(Object.keys(shownHrefs(again)), ["8900000000000000001", "8900000000000000002"],
    "the kept choice did not hide the pull request");

  // What a device may hold instead: damaged, of another shape, or naming a kind this page does not
  // know. Each reads as on, kind by kind, and nothing in it is trusted to hide anything else. A choice
  // kept before Issues, Files and Other existed still holds, and they start on. `#266
  // link-filter-kinds`.
  for (const [held, pressed] of [
    ["not json", ALL_ON],
    ['{"pr":true}', ALL_ON],
    ['["pr","commit","action"]', ["false", "false", "false", "true", "true", "true"]],
    ['["action","issues","wiki",7,"pr","other"]', ["false", "true", "false", "true", "true", "false"]],
  ]) {
    const store = new Map(page.storage);
    store.set(HIDDEN_KINDS_KEY, held);
    const kept = reloadWith(store, channel());
    await signIn(kept);
    await reopenedChannel(kept);
    await showLinks(kept);
    await urlsOnly(kept);
    assert.deepStrictEqual(kindsPressed(kept), pressed, `a device holding ${held} reads as ${kindsPressed(kept)}`);
  }

  // THE CONTROL: with nothing written, there is nothing for the reload above to find.
  const forgetful = newPage(new Map(), await brokenModule([{ file: "src/present/rows/linkkinds.ts",
    find: "        deps.storage().setItem(LINK_KINDS_KEY,", replace: "        void (LINK_KINDS_KEY," }]));
  await signIn(forgetful);
  await showDiscord(forgetful, [message({ content: `${REPO}/pull/41` })]);
  await showLinks(forgetful);
  await urlsOnly(forgetful);
  await tapKind(forgetful, "pr");
  assert.equal(forgetful.storage.has(HIDDEN_KINDS_KEY), false, "the test cannot tell a kept choice from none");
});

// `#620 link-url-chip`. The owner, under Links with Files on and every link reading "REPO:README.md":
// "When we're in URL search mode I would like to have a little chip named URL alongside the other
// filters for files and so on. When I click that it switches back to raw URLs instead of the render
// hyperlink and that would at least let me see where these files live." And: "the URL button is a
// proper filter composed with a type search term in the search bar" — the text still finds a message
// by the address in it, whichever way its links are written. Redesigned (`#211 link-filter`): Links
// first keeps whole messages, and that chip is the menu's URLs only checkbox, kept on no device.

const LINK_RAW_KEY_NAME = "vibe-talk.voice.link-raw-urls";
/** The README the server labels by its folder, as src/link_labels.rs does. */
const README = `${REPO}/blob/main/vibe-talk/README.md`;

/** What a listed link says, its address parts (and any name span) together. */
const linkSays = (a) => a.text();
const linkWords = (page) => unfiltered(page, "discord-log").flatMap((li) => linksOf(li).map(linkSays));

/** A channel with a labelled README, a named document, a bare address and a message with none. */
const urlChannel = () => [
  message({ id: "8910000000000000001", content: `The notes: ${README}`,
    content_html: `<p>The notes: <a href="${README}" title="${README}" target="_blank" rel="noopener noreferrer nofollow">vibe-talk/README.md</a></p>\n` }),
  message({ id: "8910000000000000002", content: "Background: [the guide](https://docs.example.com/guide)" }),
  message({ id: "8910000000000000003", content: `The fix: ${REPO}/pull/41` }),
  message({ id: "8910000000000000004", content: "No link here." }),
];
const LABELS = ["vibe-talk/README.md", "the guide", `${REPO}/pull/41`];
const ADDRESSES = [README, "https://docs.example.com/guide", `${REPO}/pull/41`];
const NAMED = [`vibe-talk/README.md — ${README}`, "the guide — https://docs.example.com/guide", `${REPO}/pull/41`];

test("URLs only lists each link as its whole address, Include link text names it too, and neither is kept or a kind", async () => {
  // No URL chip: two checkboxes in the menu, the second dependent on the first.
  assert.ok(!HTML_CODE.includes('id="link-raw"'), "the old URL chip came back");
  const group = HTML_CODE.slice(HTML_CODE.indexOf('id="link-kinds"'));
  assert.match(group, /<input id="links-urls-only" type="checkbox" \/>URLs only/);
  assert.match(group, /<input id="links-include-text" type="checkbox" disabled \/>Include link text/);
  // An address is wrapped, never cut short: URLs only is checked to see all of it.
  const rawCss = cssBlock(".row-links[data-raw] .row-link");
  assert.match(rawCss, /white-space: normal/, "an address under URLs only is kept on one line and cut short");
  assert.match(rawCss, /overflow-wrap: anywhere/, "a part of an address too long for a line runs off the side");

  const page = newPage();
  await signIn(page);
  await showDiscord(page, urlChannel());
  await showLinks(page);
  assert.equal(page.el("links-urls-only").checked, false, "URLs only starts checked");
  assert.equal(page.el("links-include-text").checked, false);
  assert.equal(page.el("links-include-text").disabled, true);
  assert.equal(page.el("link-kind-chips").hidden, true, "the kinds stand before URLs only");
  assert.equal(unfiltered(page, "discord-log").length, 3);
  assert.deepStrictEqual(linkWords(page), [], "whole messages grew a link list by default");

  await urlsOnly(page);
  assert.equal(page.el("links-urls-only").checked, true);
  assert.equal(page.el("links-include-text").disabled, false, "Include link text stayed disabled under URLs only");
  assert.equal(page.el("link-kind-chips").hidden, false);
  assert.deepStrictEqual(linkWords(page), ADDRESSES, "URLs only does not write the raw addresses");
  assert.deepStrictEqual(unfiltered(page, "discord-log").flatMap((li) => linksOf(li).map((a) => [a.getAttribute("href"), a.getAttribute("title")])),
    ADDRESSES.map((href) => [href, href]));
  // Broken after its slashes, and only between parts of the address, so it wraps where a reader looks.
  const readme = unfiltered(page, "discord-log").flatMap(linksOf)[0];
  const parts = readme.children.filter((node) => node.tagName === "#text").map((node) => node.textContent);
  assert.deepStrictEqual(parts, ["https:/", "/", "github.com/", "example/", "project/", "blob/", "main/", "vibe-talk/", "README.md"]);
  assert.ok(readme.children.every((node, i) => (i % 2 === 0 ? node.tagName === "#text" : node.tagName === "wbr")),
    "the address is not its parts with a break between each");

  // The kinds still choose which: Files off takes the README away.
  await tapKind(page, "file");
  assert.deepStrictEqual(linkWords(page), ADDRESSES.slice(1));
  await tapKind(page, "file");
  // The words are read in the URLs: "blob" is in one address and in no body or label.
  await search(page, "blob");
  await page.settle();
  assert.deepStrictEqual(linkWords(page), [README], "the text did not find the README by its address");
  await page.el("search-field").setValue("");
  await page.settle();

  // Include link text: each display name that is not the address, then the address; off again, bare.
  await includeLinkText(page);
  assert.deepStrictEqual(linkWords(page), NAMED, "Include link text did not name the links");
  await includeLinkText(page, false);
  assert.deepStrictEqual(linkWords(page), ADDRESSES);
  await includeLinkText(page);
  // URLs only off: the whole messages, the kinds and the dependent box standing down.
  await urlsOnly(page, false);
  assert.deepStrictEqual(linkWords(page), [], "unchecking URLs only kept the listing");
  assert.equal(page.el("link-kind-chips").hidden, true);
  assert.equal(page.el("links-include-text").disabled, true);
  assert.equal(unfiltered(page, "discord-log").length, 3);

  // Nothing is kept: each turn-on resets both boxes, and a reload holding even the old URL
  // chip's "on" still opens on whole messages.
  await urlsOnly(page);
  await page.el("links-filter").click();
  await page.settle();
  await page.el("links-filter").click();
  await page.settle();
  assert.equal(page.el("links-urls-only").checked, false, "a turn-on kept URLs only");
  assert.equal(page.el("links-include-text").checked, false, "a turn-on kept Include link text");
  assert.deepStrictEqual(linkWords(page), []);
  const store = new Map(page.storage);
  store.set(LINK_RAW_KEY_NAME, "on");
  const again = reloadWith(store, urlChannel());
  await signIn(again);
  await reopenedChannel(again);
  await showLinks(again);
  assert.equal(again.el("links-urls-only").checked, false, "the old URL choice checked URLs only");
  assert.deepStrictEqual(linkWords(again), [], "a reload stripped the messages");
  await urlsOnly(again);
  assert.deepStrictEqual(linkWords(again), ADDRESSES);

  // THE CONTROL: with the address never written, this sees the names stay.
  const blind = newPage(new Map(), await brokenModule([{ file: "src/view/channel/rowlinks.ts",
    find: '      if (mode === "names") anchor.textContent = link.name;',
    replace: "      if (true) anchor.textContent = link.name;" }]));
  await signIn(blind);
  await showDiscord(blind, urlChannel());
  await showLinks(blind);
  await urlsOnly(blind);
  assert.deepStrictEqual(linkWords(blind), LABELS, "the test cannot tell an address from a name");
});

test("a rendered body with no anchor still holds its raw Slack and code links, whole, whatever kinds are kept hidden", async () => {
  // Regression: anchors alone were read from a rendered body, so a written address the rendering
  // left as text (in code here) was invisible to Links, and a kept hidden kind gated the rest.
  const blob = `${REPO}/blob/main/docs/guide.md`;
  const page = newPage(new Map([[HIDDEN_KINDS_KEY, '["other"]']]));
  await signIn(page);
  await showDiscord(page, [
    message({ id: "8920000000000000001", author: "alice", content: "angle words <https://example.com/angle> after",
      content_html: "<p>angle words <code>&lt;https://example.com/angle&gt;</code> after</p>\n" }),
    message({ id: "8920000000000000002", author: "bob", content: "labelled <https://example.org/plan|the plan> after",
      content_html: "<p>labelled <code>&lt;https://example.org/plan|the plan&gt;</code> after</p>\n" }),
    message({ id: "8920000000000000003", author: "carol", content: `the file ${blob} after`,
      content_html: `<p>the file <code>${blob}</code> after</p>\n` }),
    message({ id: "8920000000000000004", author: "dave", content: "rendered only after",
      content_html: '<p>rendered <a href="https://example.net/rendered" target="_blank" rel="noopener noreferrer nofollow">only</a> after</p>\n' }),
    message({ id: "8920000000000000005", author: "erin", content: "nothing to open", content_html: "<p>nothing to open</p>\n" }),
  ]);
  await showLinks(page);
  const rows = unfiltered(page, "discord-log");
  assert.deepStrictEqual(rows.map((li) => li.getAttribute("data-id")),
    ["8920000000000000001", "8920000000000000002", "8920000000000000003", "8920000000000000004"],
    "a raw link in a rendered body, or a kept hidden kind, lost a whole message");
  for (const li of rows) {
    assert.equal(li.getAttribute("data-links-view"), null, "a message was stripped by default");
    assert.equal(rowLinkList(li), undefined);
    assert.ok(li.text().includes("after"), "the whole message is not there");
  }
  assert.equal(page.el("search-count").textContent, "4 of 5 loaded");
  // Only under URLs only do the kept kinds apply: Other hidden leaves the file alone.
  await urlsOnly(page);
  assert.deepStrictEqual(shownHrefs(page), { "8920000000000000003": [blob] },
    "hidden kinds did not apply under URLs only");
  await tapKind(page, "other");
  assert.deepStrictEqual(shownHrefs(page), {
    "8920000000000000001": ["https://example.com/angle"],
    "8920000000000000002": ["https://example.org/plan"],
    "8920000000000000003": [blob],
    "8920000000000000004": ["https://example.net/rendered"],
  }, "the union of rendered anchors and written links is not listed");
});

test("URLs only reads words and phrases in the hrefs, link text only when included, and dates compose per message", async () => {
  const page = newPage();
  await signIn(page);
  await showDiscord(page, [
    message({ id: "8930000000000000001", author: "alice", timestamp: "2026-08-10T12:00:00.000Z",
      content: "quokka notes [zebra guide](https://example.com/kestrel-old)" }),
    message({ id: "8930000000000000002", author: "bob", timestamp: "2026-08-19T12:00:00.000Z",
      content: "quokka notes [zebra guide](https://example.com/kestrel-new)" }),
    message({ id: "8930000000000000003", author: "carol", timestamp: "2026-08-19T13:00:00.000Z",
      content: "quokka notes with no link" }),
  ]);
  const ids = () => unfiltered(page, "discord-log").map((li) => li.getAttribute("data-id"));
  const type = async (query) => { await page.el("search-field").setValue(query); await page.settle(); };
  await showLinks(page);
  await type("quokka");
  assert.deepStrictEqual(ids(), ["8930000000000000001", "8930000000000000002"], "the body is not searched by default");
  // A link term never rescues a message past its date, in either mode.
  await type("kestrel after:2026-08-15");
  assert.deepStrictEqual(ids(), ["8930000000000000002"], "an old linked message bypassed after:");
  await type("quokka");
  await urlsOnly(page);
  assert.deepStrictEqual(ids(), [], "a term only in the body passed under URLs only");
  await type("kestrel");
  assert.deepStrictEqual(ids(), ["8930000000000000001", "8930000000000000002"], "a term in the href failed");
  assert.deepStrictEqual(linkWords(page), ["https://example.com/kestrel-old", "https://example.com/kestrel-new"]);
  await type("zebra");
  assert.deepStrictEqual(ids(), [], "a label term passed before Include link text");
  await includeLinkText(page);
  assert.deepStrictEqual(ids(), ["8930000000000000001", "8930000000000000002"], "a label term failed with link text");
  assert.deepStrictEqual(linkWords(page),
    ["zebra guide — https://example.com/kestrel-old", "zebra guide — https://example.com/kestrel-new"]);
  await type('"zebra guide"');
  assert.deepStrictEqual(ids(), ["8930000000000000001", "8930000000000000002"], "a label phrase failed with link text");
  await includeLinkText(page, false);
  assert.deepStrictEqual(ids(), [], "a label phrase passed on the hrefs alone");
  await type("kestrel after:2026-08-15");
  assert.deepStrictEqual(ids(), ["8930000000000000002"], "URLs only let an old message past after:");
});

test("the Links menu: Escape and an outside press close it alone, Links reopens it, and Links with it open turns the filter off", async () => {
  const page = newPage();
  await signIn(page);
  await showDiscord(page, [
    message({ id: "8940000000000000001", content: "see https://example.com/menu" }),
    message({ id: "8940000000000000002", content: "nothing to open" }),
  ]);
  await showLinks(page);
  const menu = page.el("link-kinds");
  const filter = page.el("links-filter");
  assert.equal(menu.hidden, false, "turning Links on did not pop the menu open");
  assert.equal(filter.getAttribute("aria-expanded"), "true");
  assert.equal(page.el("links-include-text").disabled, true);
  await urlsOnly(page);
  await includeLinkText(page);
  // Escape in the menu puts the menu away, the filter and its boxes standing.
  await menu.dispatch("keydown", { key: "Escape", preventDefault() {}, stopPropagation() {} });
  await page.settle();
  assert.equal(menu.hidden, true, "Escape did not close the menu");
  assert.equal(filter.getAttribute("aria-pressed"), "true", "Escape turned Links off");
  assert.equal(filter.getAttribute("aria-expanded"), "false");
  assert.deepStrictEqual(linkWords(page), ["https://example.com/menu"], "Escape dropped URLs only");
  // Links while on with the menu closed reopens it, and does not turn the filter off.
  await filter.click();
  await page.settle();
  assert.equal(menu.hidden, false, "Links did not reopen its menu");
  assert.equal(filter.getAttribute("aria-pressed"), "true");
  assert.equal(page.el("links-urls-only").checked, true, "reopening reset URLs only");
  assert.equal(page.el("links-include-text").checked, true);
  // A press outside closes the menu alone too.
  await page.documentEvent("pointerdown", { target: page.el("discord-log"), pointerId: 1, pointerType: "mouse", button: 0 });
  await page.settle();
  assert.equal(menu.hidden, true, "an outside press did not close the menu");
  assert.equal(filter.getAttribute("aria-pressed"), "true", "an outside press turned Links off");
  assert.equal(unfiltered(page, "discord-log").length, 1);
  // Reopened, then Links with it open turns the filter off; the next turn-on resets the boxes.
  await filter.click();
  await page.settle();
  assert.equal(menu.hidden, false);
  await filter.click();
  await page.settle();
  assert.equal(filter.getAttribute("aria-pressed"), "false", "Links with its menu open stayed on");
  assert.equal(menu.hidden, true);
  assert.equal(unfiltered(page, "discord-log").length, 2);
  await filter.click();
  await page.settle();
  assert.equal(menu.hidden, false);
  assert.equal(page.el("links-urls-only").checked, false, "a turn-on kept URLs only");
  assert.equal(page.el("links-include-text").checked, false);
  assert.equal(page.el("links-include-text").disabled, true);
  assert.equal(page.el("link-kind-chips").hidden, true);
  assert.deepStrictEqual(linkWords(page), [], "a turn-on stripped the message");
});

test("a kind turned off or on keeps a reader at the newest line there, and asks the server for nothing", async () => {
  const page = newPage();
  await signIn(page);
  const area = page.el("scroll-area");
  // Short messages, so no row is folded to a fixed height and every link drawn or taken away moves
  // the foot of the list: half of them a pull request.
  await showDiscord(page, Array.from({ length: 30 }, (_unused, i) =>
    message({ id: String(i + 1), content: `note ${i}: ${i % 2 ? `${REPO}/pull/${i}` : `https://example.com/${i}`}` })));
  await showLinks(page);
  await urlsOnly(page);
  assert.ok(area.scrollHeight > 3 * area.clientHeight, "the fixture is not tall enough to leave a reader short of its foot");
  assert.ok(atBottomOf(area), "Links did not put the reader at the newest link");
  const reads = page.pageReads;
  await tapKind(page, "pr");
  assert.ok(atBottomOf(area), "turning PRs off left the reader short of the newest link");
  // The list is shorter now. A browser puts a reader who was at its foot at the new foot by itself;
  // this fixture keeps an offset only as it is written, so it is written as a browser would leave it.
  area.scrollTop = area.scrollHeight;
  await tapKind(page, "pr");
  // The list grew under the reader by fifteen links, and the page took them to its new foot.
  assert.ok(atBottomOf(area), "turning PRs back on left the reader short of the newest link");
  assert.equal(page.pageReads, reads, "a kind cost a round trip to the server");
});

// `#212 link-filter`, from review. A list the filters empty says why at its head (`#search-empty`), but
// its rows' going does not make it short: the channel's composer stays below every list, so with the
// bar's room above it the list still overflowed a phone, and a reader at the newest line — where Links
// and the kinds leave one — had the sentence scrolled up under the kinds of link it names, or off the
// screen with the keyboard up. tests/offline_cache_browser.py measures that; this pins down where the
// page puts the reader. Hidden rows keep their height in this fixture, which stands in for the composer.

test("a list the filters empty is shown from its head, where it says why, and filled again opens at its newest", async () => {
  const run = async (script) => {
    const page = newPage(new Map(), script);
    await signIn(page);
    await showDiscord(page, Array.from({ length: 30 }, (_unused, i) =>
      message({ id: String(i + 1), content: `note ${i}: ${REPO}/pull/${i + 1}` })));
    await showLinks(page);
    await urlsOnly(page);
    // The composer below every list keeps it overflowing a phone with all its rows gone, which is the
    // whole reason the sentence needs the reader taken to it. A tall line under the box stands in for
    // it here, where a filtered-out row takes no room and a short list could not be scrolled at all.
    page.el("channel-compose-state").textContent = "a line under the message box. ".repeat(40);
    await page.el("scroll-area").dispatch("scroll");
    page.el("scroll-area").scrollTop = page.el("scroll-area").scrollHeight;
    return page;
  };
  const page = await run(SCRIPT);
  const area = page.el("scroll-area");
  const sentence = page.el("search-empty");
  const sentenceInView = () => {
    const box = sentence.getBoundingClientRect();
    return !sentence.hidden && box.top >= 0 && box.bottom <= area.clientHeight;
  };
  assert.ok(atBottomOf(area) && area.scrollTop > 2 * area.clientHeight,
    "the fixture does not leave a reader at the newest line a screen or more below the head of the list");

  // Every link is a pull request: PRs off empties the list, and the reader is taken to the sentence.
  await tapKind(page, "pr");
  assert.equal(sentence.textContent, "No links left once PRs are hidden — turn them back on under the Links button.");
  assert.equal(area.scrollTop, 0, "the reader was left at the foot of a list that says why it is empty at its head");
  assert.ok(sentenceInView(), "the sentence is not on screen");
  // The scroll that put the reader there, as a browser delivers it: no jump is offered past the sentence.
  await area.dispatch("scroll");
  assert.equal(page.el("jump-newest").hidden, true, "the jump offers a newest message in a list with none shown");
  // PRs on from there: the links are back, and the list opens at its newest, not its oldest.
  await tapKind(page, "pr");
  assert.equal(sentence.hidden, true);
  assert.ok(atBottomOf(area), "the links came back with the reader at the oldest of them");

  // The same for the search text: matching nothing, the sentence; matching again, the newest line.
  await page.el("search-field").setValue("no such words");
  assert.equal(sentence.textContent, "None of the loaded messages with a link match that search.");
  assert.equal(area.scrollTop, 0, "text that matches nothing left the reader short of the sentence");
  await page.el("search-field").setValue("pull");
  assert.equal(sentence.hidden, true);
  assert.ok(atBottomOf(area), "text that matches again left the reader at the oldest match");

  // Only after the reader's own act: a poll redrawing the emptied list leaves a reader who went down
  // to the composer at the composer.
  await tapKind(page, "pr");
  area.scrollTop = area.scrollHeight;
  await reReadChannel(page);
  assert.equal(sentence.hidden, false);
  assert.ok(atBottomOf(area), "a poll took the reader from the composer back up to the sentence");

  // THE CONTROLS: each half of `placeForFilter`, and the jump, taken out, and the step above that
  // needs it fails.
  const unplaced = await run(await brokenModule([{ file: "src/view/channel/filterplace.ts",
    find: "    if (deps.listEmptied()) {\n      deps.toPosition(area, 0);", replace: "    if (deps.listEmptied()) {\n      void 0;" }]));
  await tapKind(unplaced, "pr");
  assert.ok(unplaced.el("scroll-area").scrollTop > 0, "the test cannot see a reader left below the sentence");
  const jumping = await run(await brokenModule([{ file: "src/view/channel/folding.ts",
    find: "      shown = !deps.listEmptied() && (Boolean((inScrollback as Record<string, boolean>)[deps.view()]) || (jumpNewestWanted as Record<string, boolean | number>)[deps.view()] !== false);",
    replace: "      shown = Boolean((inScrollback as Record<string, boolean>)[deps.view()]) || (jumpNewestWanted as Record<string, boolean | number>)[deps.view()] !== false;" }]));
  await tapKind(jumping, "pr");
  await jumping.el("scroll-area").dispatch("scroll");
  assert.equal(jumping.el("jump-newest").hidden, false, "the test cannot see a jump offered over an emptied list");
  const unfilled = await run(await brokenModule([{ file: "src/view/channel/filterplace.ts", find: "      if (anchor || wasEmptied) deps.scrollToNewest();", replace: "      if (false) deps.scrollToNewest();" }]));
  await tapKind(unfilled, "pr");
  await tapKind(unfilled, "pr");
  assert.ok(!atBottomOf(unfilled.el("scroll-area")), "the test cannot see links come back above the reader");
});

test("Links over a channel with no link shows the sentence, and off puts the reader back where they were", async () => {
  const page = newPage();
  await signIn(page);
  await showDiscord(page, Array.from({ length: 30 }, (_unused, i) =>
    message({ id: String(i + 1), content: `note ${i}: nothing to open in this one` })));
  const area = page.el("scroll-area");
  assert.ok(area.scrollHeight > 3 * area.clientHeight, "the fixture is not tall enough to leave a reader mid-list");
  await page.el("search-toggle").click();
  await page.settle();
  area.scrollTop = Math.round((area.scrollHeight - area.clientHeight) / 2);
  const top = area.scrollTop;
  await page.el("links-filter").click();
  await page.settle();
  assert.equal(page.el("search-empty").textContent, "No links in the messages loaded so far.");
  assert.equal(area.scrollTop, 0, "Links on left the reader at the newest line, below the sentence");
  // Off, the list is the one it was, and the reader's own place stands: not the newest line an
  // emptied list is filled again at.
  await page.el("links-filter").click();
  await page.settle();
  assert.equal(page.el("search-empty").hidden, true);
  assert.equal(area.scrollTop, top, "Links off lost the reader's place");
});

// `#216 compose-hint`. The owner: the "Message the main channel" line read as one more message, in
// the same type as the messages. There is no heading line now: the box says where the message goes in
// its placeholder and names itself with the same words, in the main channel and in a thread alike.
test("the channel composer says where the message goes in its placeholder, not in a heading line", () => {
  assert.doesNotMatch(HTML_CODE, /id="channel-compose-label"/, "the composer's heading line came back");
  assert.match(HTML_CODE, /id="channel-compose-text"[^>]*placeholder="Message the main channel…"[^>]*aria-label="Message the main channel"/);
  assert.match(PAGE_CODE, /const destination = deps.selection\(\)\.threadId \? "Reply in this thread" : "Message the main channel";/);
  assert.match(PAGE_CODE, /\(deps\.el\("channel-compose-text"\) as HTMLTextAreaElement\)\.placeholder = `\$\{destination\}…`;/);
  assert.doesNotMatch(SCRIPT_CODE, /Write a message…|Write a thread reply…/, "the old, less informative hint came back");
});

// --- `#890 voice-page-linked-highlight` -------------------------------------------------------------------

/** The page opened on a link to `linkedThreadData`'s answer `204` in its thread. */
async function openedOnLink({ script = SCRIPT } = {}) {
  const data = linkedThreadData();
  const page = newPage(new Map(), script, (p) => {
    p.enableHistory();
    p.setAddress({ search: "?c=1110000000000000001&v=thread&t=spaces%2FA%2Fthreads%2Fanother" +
      "&m=discord%3A1110000000000000001%3A204%3Aspaces%252FA%252Fthreads%252Fanother" });
  });
  page.threadingSupported = true;
  page.threads = data.threads;
  await signIn(page);
  await showDiscord(page, data.messages);
  await untilDeepLink(page, () => rowWithId(page, "204")?.getAttribute("data-landed") === "true");
  return page;
}

/** The ids of the rows marked as the linked message, in the list on screen. */
const linkedIds = (page) => page.el("discord-log").children
  .filter((row) => row.getAttribute("data-linked") === "true").map((row) => row.getAttribute("data-id"));

/** Scroll Main's list so `row` stands just under its top. */
async function bringOnScreen(page, row) {
  const area = page.el("scroll-area");
  area.scrollTop += row.getBoundingClientRect().top - area.getBoundingClientRect().top - 40;
  await area.dispatch("scroll");
  await page.settle();
}

/** The note at the head of `row`, saying it is the linked message. */
const linkedNote = (row) => row && row.children.find((node) => node.className === "linked-marker");

test("`#890 voice-page-linked-highlight`: the message a page opens on stays marked through the mouse, the keys, a scroll and the list drawn again, until Esc", async () => {
  const page = await openedOnLink();
  assert.deepStrictEqual(linkedIds(page), ["204"], "the linked message is not the one marked");
  const note = linkedNote(rowWithId(page, "204"));
  assert.ok(note, "no note on the linked message");
  assert.match(note.text(), /Linked message/);
  const clear = note.descendants().find((node) => node.className === "linked-marker-clear");
  assert.equal(clear.getAttribute("aria-label"), "Stop highlighting the linked message");
  // The landing's flash fades; the mark does not.
  await passTime(page, 3000);
  await page.settle();
  assert.equal(rowWithId(page, "204").getAttribute("data-landed"), null, "fixture: the landing's flash did not fade");
  assert.deepStrictEqual(linkedIds(page), ["204"], "the mark went with the landing's flash");

  // The mouse crossing another message selects it, and leaves the mark where it is.
  const other = page.el("discord-log").children.find((row) => row.getAttribute("data-id") !== "204");
  await mouseTo(page, other, 20, other.getBoundingClientRect().top + 5);
  assert.equal(other.getAttribute("data-selected"), "true", "fixture: the mouse did not select the message it crossed");
  assert.deepStrictEqual(linkedIds(page), ["204"], "the mouse took the mark away");
  // The keys moving the selection.
  await press(page, page.el("scroll-area"), "ArrowUp");
  await press(page, page.el("scroll-area"), "ArrowDown");
  await press(page, page.el("scroll-area"), "ArrowDown");
  assert.notEqual(page.el("discord-log").children.find((row) => row.getAttribute("data-selected") === "true")?.getAttribute("data-id"),
    undefined, "fixture: the keys selected nothing");
  assert.deepStrictEqual(linkedIds(page), ["204"], "a selection change took the mark away");
  // A scroll.
  page.el("scroll-area").scrollTop = 0;
  await page.el("scroll-area").dispatch("scroll");
  await page.settle();
  assert.deepStrictEqual(linkedIds(page), ["204"], "a scroll took the mark away");
  // The list drawn again from nothing: All, and back to the thread; and the poll's re-read.
  page.el("thread-select").value = "flat";
  await page.el("thread-select").dispatch("change");
  await page.settle();
  assert.equal(page.el("discord-log").getAttribute("data-view"), "flat", "fixture: All was not drawn, so this proves nothing");
  page.el("thread-select").value = "thread:spaces/A/threads/another";
  await page.el("thread-select").dispatch("change");
  await page.settle();
  await reReadChannel(page);
  assert.ok(rowWithId(page, "204"), "fixture: the thread was not drawn again, so this proves nothing");
  assert.deepStrictEqual(linkedIds(page), ["204"], "the list drawn again lost the mark");
  assert.equal(page.el("discord-log").children.filter((row) => linkedNote(row)).length, 1, "the note is not on one row only");

  // Esc puts it out, and only it: the thread stays open, and the next Esc is Back as before.
  await bringOnScreen(page, rowWithId(page, "204"));
  await press(page, page.el("scroll-area"), "Escape");
  assert.deepStrictEqual(linkedIds(page), [], "Esc did not put the mark out");
  assert.equal(linkedNote(rowWithId(page, "204")), undefined, "the note outlived the mark");
  assert.equal(page.el("thread-heading").hidden, false, "the Esc that put out the mark also left the thread");
  assert.ok(page.pure("deepLinks.focus() === null"), "the address still names the message whose mark the reader put out");
  await press(page, page.el("scroll-area"), "Escape");
  assert.equal(page.el("thread-heading").hidden, true, "Esc after the mark was out did not go Back");
  const escEntry = page.el("keyboard-keys").descendants().find((node) => node.tagName === "kbd" && node.textContent === "Esc");
  assert.match(escEntry.parentNode.text(), /takes the mark off a linked message/, "the ? list does not say Esc puts the mark out");

  // NEGATIVE CONTROL: with the mark itself never drawn (every draw of it — as a row is built,
  // in the pass over the rows, at a landing — goes through the one `drawOn`), no list shows it.
  const bare = await openedOnLink({ script: await brokenModule([{ file: "src/view/channel/linkedmark.ts", find: "      row.setAttribute(\"data-linked\", \"true\");\n", replace: "" }]) });
  assert.deepStrictEqual(linkedIds(bare), [], "the control has the mark without any draw of it, so this proves nothing");
  bare.el("thread-select").value = "flat";
  await bare.el("thread-select").dispatch("change");
  await bare.settle();
  bare.el("thread-select").value = "thread:spaces/A/threads/another";
  await bare.el("thread-select").dispatch("change");
  await bare.settle();
  await reReadChannel(bare);
  assert.deepStrictEqual(linkedIds(bare), [], "the control kept the mark without drawing it");
});

test("`#890 voice-page-linked-highlight`: the × on its note puts the mark out, and another link moves it", async () => {
  const page = await openedOnLink();
  // Another link: the answer's own link, to the channel's first message in Main.
  await tapLink(page, linkIn(rowWithId(page, "204")));
  await untilDeepLink(page, () => page.el("thread-heading").hidden && rowWithId(page, "200")?.getAttribute("data-landed") === "true");
  assert.deepStrictEqual(linkedIds(page), ["200"], "another link did not move the mark");
  assert.ok(linkedNote(rowWithId(page, "200")), "the moved mark has no note");
  assert.equal(page.pure("deepLinks.focus() && deepLinks.focus().message"), "200", "another link lost its own place in the address");
  // Scrolled out of sight, the mark is not what Esc asks about: it stays, and Esc is left to do what it did.
  const area = page.el("scroll-area");
  area.scrollTop = area.scrollHeight;
  await area.dispatch("scroll");
  await page.settle();
  assert.ok(rowWithId(page, "200").getBoundingClientRect().bottom < area.getBoundingClientRect().top,
    "fixture: the marked message is still on screen");
  await press(page, page.el("scroll-area"), "Escape");
  assert.deepStrictEqual(linkedIds(page), ["200"], "Esc put out a mark scrolled out of sight");
  await bringOnScreen(page, rowWithId(page, "200"));
  await press(page, page.el("scroll-area"), "Escape");
  assert.deepStrictEqual(linkedIds(page), [], "Esc did not put out the mark back on screen");
  // Back in the thread, the old message is no longer marked.
  await page.browserBack();
  await untilDeepLink(page, () => !page.el("thread-heading").hidden && rowWithId(page, "204"));
  assert.deepStrictEqual(linkedIds(page), [], "the old message kept the mark after another link moved it");

  // The ×, on a page opened on the link.
  const again = await openedOnLink();
  const clear = linkedNote(rowWithId(again, "204")).descendants().find((node) => node.className === "linked-marker-clear");
  await clear.click();
  await again.settle();
  assert.deepStrictEqual(linkedIds(again), [], "the × did not put the mark out");
  assert.equal(again.el("thread-heading").hidden, false, "the × did more than put the mark out");
  // And Esc with no mark is Back, as before.
  await press(again, again.el("scroll-area"), "Escape");
  assert.equal(again.el("thread-heading").hidden, true);
});

// --- `#2863 vibe-talk-message-pop-out` -----------------------------------------------------------------
//
// The owner, 2026-11-22: pop a message that references several others out into a window of its own and
// use it as a floating index, each reference clicked to drive the main window back to it. The page draws
// the window (`fakePopupWindow` in the fixture stands for the blank window a browser hands back); nothing
// runs in it, and a tap on one of its links lands the message here with the `#2080` stay rule.

/** The ⋯ menu's Open in window on `row`, chosen as a pointer chooses it. */
async function openInWindow(page, row) {
  await rowMoreButton(row).click();
  const item = rowMoreMenu(row).children.find((node) => node.className === "row-popout-button");
  assert.ok(item, "the ⋯ menu has no Open in window");
  await item.click();
  await page.settle();
  // The menu's own level goes back through the browser, as choosing any of its items does.
  if (page.history && page.history.asked.length > 0) await page.traverse();
  await page.settle();
  return item;
}

/** The pop-out's drawing: its root, the message card, and the in-app link drawn in it. */
function popoutParts(popup) {
  const root = popup.document.body.children[0];
  const card = root.children.find((node) => node.className === "popout-message");
  const link = card.descendants().find((node) => node.tagName === "a" && node.hasAttribute("data-msg"));
  const show = root.descendants().find((node) => node.className === "popout-show");
  const stale = root.children.find((node) => node.className === "popout-stale");
  return { root, card, link, show, stale };
}

/** A tap at `target` inside the pop-out, heard where the page listens (its drawing's root). */
async function tapInPopout(page, popup, target, extra = {}) {
  const event = { target, button: 0, prevented: false, preventDefault() { this.prevented = true; }, ...extra };
  await popoutParts(popup).root.dispatch("click", event);
  await page.settle();
  return event;
}

test("`#2863 vibe-talk-message-pop-out`: Open in window draws the message into a blank window of its own, and a tap on its link there lands the linked message HERE in the view on screen, as ONE jump entry Back undoes, the window left as it was", async () => {
  const page = await linkedPage();
  assert.equal(page.el("thread-select").value, "flat", "fixture: the channel did not open in All");
  const row = rowWithId(page, "300");
  const item = await openInWindow(page, row);
  assert.equal(item.textContent, "Open in window");
  assert.equal(rowMoreMenu(row).hidden, true, "the ⋯ menu stayed open after choosing Open in window");
  assert.equal(page.opens.length, 1, "Open in window did not open exactly one window");
  const [opened] = page.opens;
  assert.equal(opened.url, "", "the window is not a blank one this page draws into");
  assert.equal(opened.name, `vibe-talk-message-${CHANNEL.id}-300`, "the window is not named for its message");
  assert.match(opened.features, /^popup,width=\d+,height=\d+$/, "the window is not asked for as a popup");
  assert.doesNotMatch(opened.features, /noopener/, "a noopener window could not be drawn into");
  const [popup] = page.popups;
  assert.ok(popup.focuses >= 1, "the window was not brought forward");

  // Drawn: the page's own stylesheets by address, a header, and the body as a row draws it, carrying
  // none of the main document's listeners (each would act on this page's columns, not that window).
  const doc = popup.document;
  assert.deepStrictEqual(doc.head.children.map((node) => [node.tagName, node.getAttribute("rel"), node.getAttribute("href")]),
    [["link", "stylesheet", "/style.css"], ["link", "stylesheet", "/voice.css"]], "the window does not load the page's stylesheets");
  assert.equal(doc.body.className, "popout-body");
  assert.match(doc.title, new RegExp(`#${CHANNEL.label}`), "the window's title does not name the channel");
  const { card, link, show, stale } = popoutParts(popup);
  assert.equal(card.getAttribute("data-id"), "300");
  assert.ok(link, "the message's link is not drawn in the window");
  assert.equal(link.getAttribute("data-msg"), msgMark(CHANNEL.id, "204", "spaces/A/threads/another"));
  assert.equal(link.listeners.size, 0, "the drawing carried a listener of the main document");
  assert.equal(link.getAttribute("target"), "_blank", "a link left to the browser would navigate the window away");
  assert.equal(show.textContent, "Show in main window");
  assert.equal(stale.hidden, true, "a fresh window says it is stale");
  assert.deepStrictEqual(backFacts(page), { depth: 0, tag: "top" }, "opening the window left a level on this page's Back");

  // A tap on the link in the window: the reply lands here, in All, where All shows it (the stay rule);
  // no thread opens, and the jump is one level Back undoes.
  const beforeTap = page.history.index;
  const tap = await tapInPopout(page, popup, link);
  assert.equal(tap.prevented, true, "the tap was left to the browser, which would leave for the chat service");
  await untilDeepLink(page, () => rowWithId(page, "204")?.getAttribute("data-landed") === "true");
  assert.equal(page.el("thread-select").value, "flat", "the pop-out's link left All for the thread view");
  assert.equal(page.el("thread-heading").hidden, true, "the pop-out's link opened the reply's thread");
  assert.equal(page.history.index - beforeTap, 1, "the jump did not take exactly one entry");
  assert.deepStrictEqual(backFacts(page), { depth: 1, tag: "jump" }, "the jump is not one level over the channel");
  assert.ok(page.mainFocuses >= 1, "the main window did not ask for the focus back");
  assert.equal(popup.closed, false, "the window closed after a tap");
  assert.equal(popoutParts(popup).card.getAttribute("data-id"), "300", "the window's drawing changed after a tap");
  await page.browserBack();
  await untilDeepLink(page, () => statusText(page) === "Back where you were.");
  assert.deepStrictEqual(backFacts(page), { depth: 0, tag: "top" }, "Back did not undo the pop-out's jump");

  // A modified tap is the browser's (a new tab), as on any link here.
  const modified = await tapInPopout(page, popup, link, { metaKey: true });
  assert.equal(modified.prevented, false, "a Cmd-tap in the window was taken from the browser");

  // Show in main window lands the popped message itself.
  await show.click();
  await page.settle();
  await untilDeepLink(page, () => rowWithId(page, "300")?.getAttribute("data-landed") === "true");

  // The same message again: the same window, drawn again, not a second one.
  await openInWindow(page, rowWithId(page, "300"));
  assert.equal(page.opens.length, 2);
  assert.equal(page.opens[1].name, opened.name, "the same message asked for a second window");
  assert.equal(page.popups.length, 1, "the same message stacked a duplicate window");

  // NEGATIVE CONTROL: without the stay rule the same tap opens the reply's thread.
  const strayed = await linkedPage({ script: await brokenModule([{ file: "src/view/shell/navigation.ts",
    find: "jumpFromSpot(ref, spot, { stay: true, enter })", replace: "jumpFromSpot(ref, spot, { enter })" }]) });
  await openInWindow(strayed, rowWithId(strayed, "300"));
  await tapInPopout(strayed, strayed.popups[0], popoutParts(strayed.popups[0]).link);
  await untilDeepLink(strayed, () => rowWithId(strayed, "204")?.getAttribute("data-landed") === "true");
  assert.equal(strayed.el("thread-heading").hidden, false, "the control without the stay rule stayed in All anyway");
});

test("`#2863 vibe-talk-message-pop-out`: from Documents a tap in the window brings the channel up and lands there; a blocked window says so and stays said; when this page goes away its windows say they are stale, their links inert", async () => {
  const page = await linkedPage();
  await openInWindow(page, rowWithId(page, "300"));
  const [popup] = page.popups;
  await enterDocs(page);
  await tapInPopout(page, popup, popoutParts(popup).link);
  await untilDeepLink(page, () => rowWithId(page, "204")?.getAttribute("data-landed") === "true");
  assert.equal(page.tab(), "discord", "the tap from Documents did not bring the channel up");
  await page.browserBack();
  await untilDeepLink(page, () => page.tab() === "docs");
  assert.equal(statusText(page), "Back on the Documents list.", "Back did not return to Documents");
  await enterChannel(page);

  // Over Settings: the tap is the reader's ask for the message, so Settings closes and it lands.
  await page.el("open-settings").click();
  await page.settle();
  assert.equal(page.screen(), "settings", "fixture: Settings did not open");
  await tapInPopout(page, popup, popoutParts(popup).link);
  await untilDeepLink(page, () => page.screen() === "main" && rowWithId(page, "204")?.getAttribute("data-landed") === "true");

  // Blocked: no window, and the persistent panel says why and what to do.
  page.popupsBlocked = true;
  await openInWindow(page, rowWithId(page, "300"));
  assert.equal(page.popups.length, 1, "a blocked window was drawn anyway");
  assert.equal(page.el("error").hidden, false, "a blocked window was not reported");
  assert.match(page.el("error").textContent, /blocked the new window.*Allow pop-ups/, "the report does not name the fix");
  page.expireTimers(12000);
  assert.equal(page.el("error").hidden, false, "the blocked report faded on its own");
  page.popupsBlocked = false;

  // Stale: this page going away marks the window, in its markup, since no listener of a page that is
  // gone can be counted on to run.
  for (const fn of page.windowListenersFor("pagehide")) await fn({ type: "pagehide" });
  const { root, link, show, stale } = popoutParts(popup);
  assert.equal(stale.hidden, false, "the window does not say it is stale");
  assert.match(stale.textContent, /main window reloaded or closed.*Reopen this message from its ⋯ menu/);
  assert.equal(root.hasAttribute("data-stale"), true);
  assert.equal(link.getAttribute("href"), null, "a stale window's in-app link still goes somewhere");
  assert.equal(link.getAttribute("aria-disabled"), "true");
  assert.equal(show.disabled, true, "a stale window's Show in main window still offers itself");
  const jumpsBefore = backFacts(page);
  const tap = await tapInPopout(page, popup, link);
  assert.equal(tap.prevented, true);
  assert.deepStrictEqual(backFacts(page), jumpsBefore, "a stale window's link still drove this page");
  // A window the reader closed is forgotten: opening it again draws a fresh one.
  popup.close();
  await openInWindow(page, rowWithId(page, "300"));
  assert.equal(page.popups.length, 2, "a closed window was not replaced by a fresh one");
  assert.equal(popoutParts(page.popups[1]).stale.hidden, true, "the fresh window is stale");
});

test("`#2863 vibe-talk-message-pop-out` with `#2884 vibe-talk-scheduled-send-and-drafts-list`: a tap in the window lands here while the Drafts list is up, as one jump over the list's level; Back undoes the jump with the list still up, Back again closes it, and the drafts stand", async () => {
  const page = await linkedPage({ stored: twoDrafts() });
  assert.equal(page.el("draft-chip-label").textContent, "Drafts (2)", "fixture: the chip does not count both drafts");
  await openInWindow(page, rowWithId(page, "300"));
  const [popup] = page.popups;
  await tapDraftChip(page);
  assert.equal(page.el("drafts-list").hidden, false, "fixture: the chip did not open the Drafts list");
  assert.deepStrictEqual(backFacts(page), { depth: 1, tag: "menu:drafts" }, "fixture: the list is not one level over All");

  await tapInPopout(page, popup, popoutParts(popup).link);
  await untilDeepLink(page, () => rowWithId(page, "204")?.getAttribute("data-landed") === "true");
  assert.equal(page.el("thread-select").value, "flat", "the pop-out's link left All for the thread view");
  assert.equal(page.el("thread-heading").hidden, true, "the pop-out's link opened the reply's thread");
  assert.deepStrictEqual(backFacts(page), { depth: 2, tag: "jump" }, "the jump is not one level over the list");
  assert.equal(page.el("drafts-list").hidden, false, "the jump closed the list the reader had up");
  assert.equal(popup.closed, false, "the window closed after a tap");

  await page.browserBack();
  await untilDeepLink(page, () => statusText(page) === "Back where you were.");
  assert.equal(page.el("drafts-list").hidden, false, "undoing the jump closed the list under it");
  assert.deepStrictEqual(backFacts(page), { depth: 1, tag: "menu:drafts" }, "Back did not undo the pop-out's jump alone");

  await page.browserBack();
  await page.settle();
  assert.equal(page.el("drafts-list").hidden, true, "Back left the list up");
  assert.deepStrictEqual(backFacts(page), { depth: 0, tag: "top" }, "closing the list left its entry standing");
  assert.match(page.storage.get("vibe-talk.voice.drafts"), /draft words for 204/, "the jump lost the reply draft");
  assert.match(page.storage.get("vibe-talk.channel-drafts"), /composer draft for B/, "the jump lost the composer draft");
});

test("`#3205`: a jump whose target is drawn lands under a hung read, with no wait expired, and the read landing after holds it", async () => {
  const page = await linkedPage();
  const serve = page.timeline;
  let release = () => {};
  const held = new Promise((resolve) => { release = resolve; });
  let holding = true;
  page.timeline = async (path, options) => {
    if (holding) await held;
    return serve(path, options);
  };
  page.expireTimers(DISCORD_POLL_MS);
  await page.settle();
  await tapLink(page, linkIn(rowWithId(page, "300")));
  await page.settle();
  await page.settle();
  assert.equal(rowWithId(page, "204")?.getAttribute("data-landed"), "true",
    "the jump waited out a hung read for a row already drawn");
  const top = rowWithId(page, "204").getBoundingClientRect().top;
  holding = false;
  release();
  for (let i = 0; i < 4; i += 1) await page.settle();
  assert.ok(rowWithId(page, "204"), "the read landing after the jump lost its target");
  assert.ok(Math.abs(rowWithId(page, "204").getBoundingClientRect().top - top) <= 1,
    "the read landing after the jump moved the landed row");
});

test("`#3359 vibe-talk-mode-popup`: Escape closes Transcripts rather than the linked mark under it, and the mark is still there to put out", async () => {
  const page = await openedOnLink();
  assert.deepStrictEqual(linkedIds(page), ["204"], "fixture: the linked message isn't marked");
  await chooseMode(page, "transcripts");
  await page.settle();
  await press(page, page.el("scroll-area"), "Escape");
  await page.settle();
  assert.equal(page.el("transcripts-view").hidden, true, "Escape put out a mark nobody could see and left Transcripts up");
  assert.deepStrictEqual(linkedIds(page), ["204"], "Escape under Transcripts took the linked mark away");
  // In sight again, the same key is the mark's, as `#890` has it.
  await press(page, page.el("scroll-area"), "Escape");
  await page.settle();
  assert.deepStrictEqual(linkedIds(page), [], "Escape didn't put out the mark back in sight");
});

test("`#3359 vibe-talk-mode-popup`: Escape in a transcript day leaves a linked card beside it marked, and the cards' own Escape puts it out", async () => {
  // The mark stands in plain sight on the right, which used to be enough: Escape
  // in the day spent itself on it instead of going back to the index. A linked
  // root is the case with a card in it, since the card holds its thread's first
  // message — and two columns' cards don't cycle, which had made that card
  // invisible to Escape altogether.
  const data = threadData();
  const page = newPage(new Map(), SCRIPT, (p) => {
    p.enableHistory();
    p.setAddress({ search: "?c=1110000000000000001&v=thread&t=spaces%2FA%2Fthreads%2Fanother" +
      "&m=discord%3A1110000000000000001%3A203%3Aspaces%252FA%252Fthreads%252Fanother" });
  });
  page.threadingSupported = true;
  page.threads = data.threads;
  nameTranscriptDay(page);
  await signIn(page);
  await showDiscord(page, data.messages);
  await untilDeepLink(page, () => rowWithId(page, "203")?.getAttribute("data-landed") === "true");
  await twoColumns(page);
  await page.el("side-close").click();
  await page.settle();
  const marked = () => page.el("side-cards").children
    .filter((li) => li.getAttribute("data-linked") === "true").map((li) => li.getAttribute("data-id"));
  assert.deepStrictEqual(marked(), ["spaces/A/threads/another"], "fixture: the linked root's card isn't marked");
  await chooseMode(page, "transcripts");
  await page.settle();
  await openTranscriptDay(page);
  await press(page, page.el("scroll-area"), "Escape");
  await page.settle();
  assert.equal(page.el("transcripts-day").hidden, true, "Escape in the day spent itself on the linked card beside it");
  assert.equal(page.el("transcripts-view").hidden, false, "Escape in the day skipped the index");
  assert.deepStrictEqual(marked(), ["spaces/A/threads/another"], "Escape in the day took the right column's mark away");
  await openTranscriptDay(page);
  await press(page, page.el("side-scroll"), "Escape");
  await page.settle();
  assert.deepStrictEqual(marked(), [], "the cards' own Escape didn't put their mark out");
  assert.equal(page.el("transcripts-day").hidden, false, "the right column's Escape closed the day");
});
