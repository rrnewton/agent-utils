// The app page's tests: sending: the send path, the order of posts, one post per message, and receipts.
//
// One feature's file of the suite tests/js/voice_page.test.mjs runs, against the fixture in
// ./fixture.mjs. Run with the rest of the suite, or alone: node --test tests/js/page/sending.mjs.

import assert from "node:assert/strict";

import { CHANNEL, CSS, RETRY_FIRST_MS, SEND_UNDO_MS, SLOW_SEND, THREADS_MAIN_STORAGE,
  UNPACK_STORAGE, cardOf, cssBlock, cssRules, delayedReply, deliver, dismissedItems, errorResponse,
  forwardTimeline, freshMessagePage, heldRow, inPlaceRows, json, jumpSaysArrived, keyedChannel, message, mouseOnto,
  newPage, openReplyOn, outgoingActions, outgoingDismiss, outgoingEdit, outgoingRetry, outgoingRows,
  outgoingSpinner, parityData, parityPage, passTime, pickThread, posted, postedWhere, pressHere,
  putBackOf, reReadChannel, reloadWith, reopenedChannel, replyButton, replyInStream, retryWait,
  retryingFirst, rowOf, savedOutgoing, sendBehind, sendChannel, sentOk, serviceOf, settleSend, showDiscord,
  optionalSourceConstant, shownIds, signIn, sourceConstant, sseMessage, sseUpdate, test, threadBadge, threadData, threadedService,
  unpackedRow, TOKEN_STORAGE_KEY, storageChanged, recoverCredential, requestsUnder, wireFrom } from "./fixture.mjs";

const RETRY_FLOOR_MS = sourceConstant("OUTGOING_RETRY_FLOOR_MS");

// --- a send never moves the reader in All (`#1983 vibe-talk-all-view-send-flash`) -------------------
//
// The owner, 2026-11-20: sending in All "flashed" different messages into the spot he
// was looking at near the end of the scrollback for about a second, then his messages
// were back. The send took him to the foot at the tap (by the outgoing row's height)
// and again at the answer (by the new row's), and the receipt going put them back:
// the rows on screen moved by a row at a time and a different thread's message stood
// where his had been. A send now adds its row at the foot and moves nothing: the
// anchor row — the first on screen — keeps its place at the tap, while the post is
// on its way, at the answer, and after the echo's re-read, and the only row that
// joins the screen is the one sent.

/** Several threads in All, tall enough that the newest line is a screen of its own. */
function flashChannel(page) {
  const threads = [];
  const messages = [];
  let id = 2000;
  for (let t = 0; t < 6; t++) {
    const record = { id: `th-${t}`, root_message_id: String(id), is_root: true,
      reply_count: 7, reply_count_exact: true };
    threads.push({ id: record.id, root: null, title: `T${t}`, reply_count: 7,
      reply_count_exact: true, updated_at: null });
    for (let k = 0; k < 8; k++, id++) {
      messages.push(message({ id: String(id),
        content: `thread${t} message${k} with enough words to take a line of room on screen here`,
        thread: k === 0 ? { ...record, is_root: true } : { ...record, is_root: false } }));
    }
  }
  page.threadingSupported = true;
  page.threads = threads.map((th, t) => ({ ...th, root: messages[t * 8] }));
  page.messages = messages;
  return forwardTimeline(page);
}

/** The rows on screen, the first of them, and where it stands, as the reader sees them. */
function anchorOf(page) {
  const area = page.el("scroll-area");
  const top = area.getBoundingClientRect().top;
  const foot = top + area.clientHeight;
  const visible = [...page.el("discord-log").children]
    .filter((li) => { const r = li.getBoundingClientRect(); return r.bottom > top && r.top < foot; });
  const first = visible[0];
  return { ids: visible.map((li) => li.getAttribute("data-id")),
    anchor: first.getAttribute("data-id"), top: first.getBoundingClientRect().top,
    scrollTop: area.scrollTop };
}

for (const [where, aboveFoot] of [["on the newest line", 0], ["a little above the newest line", 120]]) {
  test(`\`#1983 vibe-talk-all-view-send-flash\`: a send in All ${where} never moves the anchor or changes what is on screen, other than adding the sent row`, async () => {
    const page = newPage();
    const server = flashChannel(page);
    await signIn(page);
    await showDiscord(page, page.messages);
    assert.equal(page.el("thread-select").value, "flat", "the channel did not open in All");
    const area = page.el("scroll-area");
    area.scrollTop = area.scrollHeight - area.clientHeight - aboveFoot;
    const before = anchorOf(page);
    assert.ok(before.ids.length >= 3, `the premise: a screen of rows in All, got ${before.ids}`);

    // The invariant at each stage: the anchor row and where it stands, and the
    // reader's scroll, exactly as before; the rows on screen before still on
    // screen, in their order; the only row that may join them is the one sent.
    const held = (now, stage) => {
      assert.equal(now.anchor, before.anchor, `${stage}: the anchor row changed`);
      assert.equal(now.top, before.top, `${stage}: the anchor row moved from ${before.top} to ${now.top}`);
      assert.equal(now.scrollTop, before.scrollTop, `${stage}: the reader was scrolled`);
      assert.deepEqual(now.ids.filter((id) => id !== "9002"), before.ids,
        `${stage}: what was on screen changed, other than the sent row joining it`);
    };
    const finish = delayedReply(page);
    await sendBehind(page, "mine, sent in All");
    held(anchorOf(page), "while the post was on its way");
    const mine = message({ id: "9002", content: "mine, sent in All" });
    finish(json(200, { posted: server.post(mine) }));
    await page.settle();
    held(anchorOf(page), "at the post's answer");
    await deliver(page, page.stream(), sseMessage(mine, { self_posted: true }));
    await page.settle();
    await page.settle();
    held(anchorOf(page), "after the echo's re-read");
    assert.ok(shownIds(page).includes("9002"), "the sent message is not in All after the send");
    assert.equal(shownIds(page)[shownIds(page).length - 1], "9002",
      "the sent message does not stand at the foot of All");
  });
}


// --- `#2230 vibe-talk-reading-row-stays-put`: the reader's OWN send through every way it comes back ---
//
// Owner 370 holds the row being read through every arrival. The reader's own send is not an arrival:
// it is never counted on the jump ("1 new" for one's own message is wrong), and it moves the reader
// exactly as `#1983` says a send does: "a send in All now adds its row at the foot and moves nothing —
// no scroll at the Send tap or at the answer outside the fitted-keyboard regime, the composer hold
// (#1839) released at the press so the send's redraws keep the reader's anchor, and a keeping re-read
// that brought nothing new (or only the reader's own send) no longer re-takes the foot." At the foot
// and mid-list alike, the anchor row keeps its place, whichever way the send comes back: drawn at the
// tap, its echo and the live read behind it, a mutation re-read, or the catch-up read after a tab return.
const OWN_SEND_PATHS = ["the optimistic draw at the tap", "a live read", "a mutation re-read", "the catch-up read after a tab return"];
for (const where of ["at the foot", "mid-list"]) {
  for (const path of OWN_SEND_PATHS) {
    test(`#2230 the reader's own send ${where}, coming back through ${path}: the anchor row stays and the jump never says it arrived`, async () => {
      const page = newPage();
      const server = flashChannel(page);
      await signIn(page);
      await showDiscord(page, page.messages);
      const area = page.el("scroll-area");
      area.scrollTop = where === "at the foot" ? area.scrollHeight - area.clientHeight : Math.round(area.scrollHeight / 3);
      await area.dispatch("scroll");
      await page.settle();
      const before = anchorOf(page);
      const finish = delayedReply(page);
      await sendBehind(page, `mine, sent ${where}`);
      if (path !== OWN_SEND_PATHS[0]) {
        const mine = message({ id: "9002", content: `mine, sent ${where}` });
        finish(json(200, { posted: server.post(mine) }));
        await page.settle();
        if (path === "a live read") {
          await deliver(page, page.stream(), sseMessage(mine, { self_posted: true }));
        } else if (path === "a mutation re-read") {
          server.edit("2003", { content: "thread0 message3, edited while the send came back" });
          await deliver(page, page.stream(), sseUpdate("edit-2230-own", page.messages.find((m) => String(m.id) === "2003")));
        } else {
          await page.setVisibility("hidden");
          page.setClock(page.clock() + 116_000);
          await page.setVisibility("visible");
        }
        await page.settle();
        await page.settle();
        await page.settle();
        assert.ok(shownIds(page).includes("9002"), `${path}: the sent message is not in the list`);
      }
      const now = anchorOf(page);
      assert.equal(now.anchor, before.anchor, `${where}, ${path}: the anchor row changed`);
      assert.equal(now.top, before.top, `${where}, ${path}: the anchor row moved from ${before.top} to ${now.top}`);
      assert.equal(jumpSaysArrived(page), false, `${where}, ${path}: the jump counted the reader's own message as new`);
    });
  }
}

// --- one destination, in the order written -------------------------------------------------------
//
// `#277 send-order`. The owner: "I write A then B but B lands first." A's POST failed, A went to
// wait for its automatic retry, and B — queued behind A only while A's POST was on the wire — went
// at once; A's retry landed after it. These hold B behind A while the page will still move A, and
// behind a refusal, and let it go when A lands, or is dismissed or edited back into its box. A
// send that may already have posted is the exception (`#3507 uncertain-send-blocks-later`, owner
// UI P0 item 175): nothing in the page will move it, so it holds nobody. Every text here is
// invented.

/** A bridge's own word that a send failed, answered at once: the owner's failure. */
const BRIDGE_FAILED = 'Example Chat returned HTTP 502: {"message":"Example Chat message send failed"}';

/** Answer every POST to the reply route as its own new message in the channel it was posted to. */
function postedAsSent(page) {
  let sent = 0;
  page.replyResponse = async (path, options) => {
    const body = JSON.parse(options.body);
    sent += 1;
    const channel = decodeURIComponent(/\/channels\/([^/]+)\/reply(\?|$)/.exec(String(path))[1]);
    return json(200, {
      posted: message({ id: `92770000000000000${String(sent).padStart(2, "0")}`, channel_id: channel,
        content: body.text, ...(body.thread_id ? { thread: { id: body.thread_id, root_message_id: null,
          is_root: false, reply_count: null, reply_count_exact: false } } : {}) }),
    });
  };
}

const sentTexts = (page) => posted(page).map((body) => body.text);

test("`#277 send-order`: a message written while the one before it waits to retry waits behind it, and both land in the order written", async () => {
  const page = await keyedChannel();
  page.replyResponse = errorResponse(502, "chat_error", BRIDGE_FAILED);
  await sendChannel(page, "A, written first");
  assert.equal(outgoingRows(page)[0].getAttribute("data-send-state"), "retrying");
  assert.match(outgoingRows(page)[0].text(), retryingFirst());

  postedAsSent(page);
  await sendBehind(page, "B, written second");
  assert.deepEqual(sentTexts(page), ["A, written first"],
    "B went while A waited to go again, so B would land first");
  const behind = outgoingRows(page)[1];
  assert.equal(behind.getAttribute("data-send-state"), "queued");
  assert.match(behind.text(), new RegExp(
    `Waiting to send… “A, written first” goes first, and goes again in ${RETRY_FIRST_MS / 1000} s\\.`));
  assert.equal(outgoingSpinner(behind), undefined, "a message waiting its turn claims to be sending");
  assert.equal(savedOutgoing(page)[1].phase, "queued", "the outbox saved B as something other than waiting");

  assert.equal(page.expireTimers(RETRY_FIRST_MS), 1, "A's retry was not armed");
  await settleSend(page);
  await settleSend(page);
  assert.deepEqual(sentTexts(page), ["A, written first", "A, written first", "B, written second"]);
  assert.equal(posted(page)[1].idempotency_key, posted(page)[0].idempotency_key, "A's retry went under another key");
  assert.notEqual(posted(page)[2].idempotency_key, posted(page)[0].idempotency_key, "B went under A's key");
  assert.equal(outgoingRows(page).length, 0, "a receipt was left behind");
  const shown = shownIds(page);
  assert.ok(shown.indexOf("9277000000000000001") < shown.indexOf("9277000000000000002"),
    `the channel shows B before A: ${shown.join(", ")}`);
});

test("`#277 send-order`: three behind one that keeps failing wait in the order written, and drain in it", async () => {
  const page = await keyedChannel();
  page.replyResponse = errorResponse(502, "chat_error", BRIDGE_FAILED);
  await sendChannel(page, "one");
  for (const text of ["two", "three", "four"]) await sendBehind(page, text);
  assert.equal(page.repliesPosted.length, 1);
  assert.deepEqual(outgoingRows(page).map((row) => row.getAttribute("data-send-state")),
    ["retrying", "queued", "queued", "queued"]);
  // Each waits behind the first message not yet sent, which is the one that is failing.
  for (const row of outgoingRows(page).slice(1)) assert.match(row.text(), /“one” goes first/);

  // The first retry fails too: the queue keeps waiting, and is told the new wait.
  assert.equal(page.expireTimers(retryWait(0)), 1);
  await settleSend(page);
  assert.equal(page.repliesPosted.length, 2, "a message behind the failing one went");
  assert.match(outgoingRows(page)[3].text(), new RegExp(`goes again in ${retryWait(1) / 1000} s\\.`));

  postedAsSent(page);
  // `>=`: the status line's own timer can share the delay.
  assert.ok(page.expireTimers(retryWait(1)) >= 1, "the second retry was not armed");
  for (let step = 0; step < 4; step += 1) await settleSend(page);
  assert.deepEqual(sentTexts(page), ["one", "one", "one", "two", "three", "four"]);
  assert.equal(outgoingRows(page).length, 0);
});

test("`#3507 uncertain-send-blocks-later`: a reload sends nothing on its own, and the queue behind an unconfirmed head drains on one Retry of its own", async () => {
  // `#277 send-order` kept B queued behind A across the reload, to go once A was retried. A's
  // retry hold isn't saved, though, so A comes back unconfirmed with nothing armed: the one
  // state that no longer blocks. The reopened page still posts nothing by itself (`#2614`), so B
  // waits for its own Retry instead, and C still waits behind B.
  const page = await keyedChannel();
  page.replyResponse = errorResponse(502, "chat_error", BRIDGE_FAILED);
  await sendChannel(page, "A, before the reload");
  await sendBehind(page, "B, behind it");
  await sendBehind(page, "C, behind B");
  assert.equal(page.repliesPosted.length, 1);
  const key = posted(page)[0].idempotency_key;

  const again = reloadWith(new Map(page.storage), [], (p) => {
    p.idempotentPostsSupported = true;
  });
  await signIn(again);
  await reopenedChannel(again);
  for (const wait of [0, 1, 2, 3].map(retryWait)) again.expireTimers(wait);
  await settleSend(again);
  assert.equal(again.repliesPosted.length, 0, "reopening the app sent a message on its own");
  const [first, second, third] = outgoingRows(again);
  assert.equal(first.getAttribute("data-send-state"), "unconfirmed");
  assert.match(first.text(), /Messages you send after it still go out\./,
    "the unconfirmed row still reads as one to clear before writing anything else");
  assert.equal(second.getAttribute("data-send-state"), "failed",
    "B stayed queued behind a send that may already have posted");
  assert.match(second.text(), /Not sent\. This page closed before this message was sent\./);
  assert.deepEqual(outgoingActions(second), ["Retry", "Edit", "Dismiss"],
    "B cannot be sent or taken back on its own terms");
  assert.equal(third.getAttribute("data-send-state"), "queued", "C stopped waiting behind B");
  assert.match(third.text(),
    /Waiting to send… “B, behind it” goes first, and was not sent\. Retry, Edit or Dismiss it to let this one go\./);
  assert.deepEqual(outgoingActions(third), ["Edit", "Dismiss"],
    "a message waiting its turn offers to send out of turn, or cannot be taken back");

  // One tap, on B rather than on the uncertain head, drains the rest in order.
  postedAsSent(again);
  await outgoingRetry(second).click();
  await settleSend(again);
  await settleSend(again);
  assert.deepEqual(sentTexts(again), ["B, behind it", "C, behind B"],
    "the queue behind the unconfirmed head did not drain, or the head went with it");
  assert.deepEqual(outgoingRows(again).map((row) => row.getAttribute("data-send-state")),
    ["unconfirmed"], "the uncertain head did not stay standing for the reader");

  // Retried at last, A lands after them under the key its first attempt carried. That is the
  // order cost, and it's the reader's decision at the moment they make it.
  await outgoingRetry(outgoingRows(again)[0]).click();
  await settleSend(again);
  assert.deepEqual(sentTexts(again), ["B, behind it", "C, behind B", "A, before the reload"]);
  assert.equal(posted(again)[2].idempotency_key, key, "A's retry after the reload went under another key");
  assert.notEqual(posted(again)[0].idempotency_key, key);
  assert.equal(outgoingRows(again).length, 0);
});

test("`#277 send-order`: dismissing the message in front lets the next one go, and so does editing it back into the box", async () => {
  const page = newPage();
  await signIn(page);
  await showDiscord(page, []);
  page.replyResponse = errorResponse(403, "refused", "You cannot post to this channel.");
  await sendChannel(page, "A, refused");
  postedAsSent(page);
  await sendBehind(page, "B, behind it");
  assert.deepEqual(sentTexts(page), ["A, refused"], "B went past a message that was not sent");
  const [refused, waiting] = outgoingRows(page);
  assert.equal(waiting.getAttribute("data-send-state"), "queued");
  assert.match(waiting.text(),
    /Waiting to send… “A, refused” goes first, and was not sent\. Retry, Edit or Dismiss it to let this one go\./);
  await outgoingDismiss(refused).click();
  await settleSend(page);
  assert.deepEqual(sentTexts(page), ["A, refused", "B, behind it"], "a Dismiss did not let B go");
  assert.equal(outgoingRows(page).length, 0);

  page.replyResponse = errorResponse(403, "refused", "You cannot post to this channel.");
  await sendChannel(page, "C, refused");
  postedAsSent(page);
  await sendBehind(page, "D, behind it");
  assert.equal(page.repliesPosted.length, 3, "D went past a message that was not sent");
  await outgoingEdit(outgoingRows(page)[0]).click();
  await settleSend(page);
  assert.deepEqual(sentTexts(page).slice(2), ["C, refused", "D, behind it"], "an Edit did not let D go");
  assert.equal(page.el("channel-compose-text").value, "C, refused", "the edited message is not in the box");
  assert.equal(outgoingRows(page).length, 0);
});

test("`#277 send-order`: a message waiting its turn can be taken back with Edit or Dismiss, but never sent out of turn", async () => {
  const page = await keyedChannel();
  page.replyResponse = errorResponse(502, "chat_error", BRIDGE_FAILED);
  await sendChannel(page, "A, failing");
  for (const text of ["B, to edit", "C, to dismiss", "D, kept"]) await sendBehind(page, text);
  const rowWith = (text) => outgoingRows(page).find((row) => row.text().includes(text));
  assert.deepEqual(outgoingActions(rowWith("B, to edit")), ["Edit", "Dismiss"], "no way to take back a waiting message");
  await outgoingEdit(rowWith("B, to edit")).click();
  await page.settle();
  assert.equal(page.el("channel-compose-text").value, "B, to edit", "Edit did not put the waiting message in the box");
  await outgoingDismiss(rowWith("C, to dismiss")).click();
  await page.settle();
  assert.equal(page.repliesPosted.length, 1, "taking a waiting message back sent something");
  assert.deepEqual(outgoingRows(page).map((row) => row.getAttribute("data-send-state")), ["retrying", "queued"]);
  assert.match(rowWith("D, kept").text(), /“A, failing” goes first/, "D stopped waiting behind A");

  postedAsSent(page);
  assert.equal(page.expireTimers(RETRY_FIRST_MS), 1);
  await settleSend(page);
  await settleSend(page);
  assert.deepEqual(sentTexts(page), ["A, failing", "A, failing", "D, kept"]);

  // Dismissed while it waited, it is kept as a message that was not sent, and goes only on Retry.
  page.expireTimers(SEND_UNDO_MS);
  await (await putBackOf(page, dismissedItems(page)[0])).click();
  await page.settle();
  const back = rowWith("C, to dismiss");
  assert.equal(back.getAttribute("data-send-state"), "failed");
  assert.match(back.text(), /Not sent\. Dismissed while it waited its turn, so it was not sent\./);
  assert.deepEqual(outgoingActions(back), ["Retry", "Edit", "Dismiss"]);
  await settleSend(page);
  assert.equal(page.repliesPosted.length, 3, "putting it back sent it");
});

test("`#277 send-order`: another thread, or another channel, does not wait for a message that is failing here", async () => {
  const page = newPage();
  const data = threadData();
  const other = { id: "2220000000000000277", label: "another channel", writable: true };
  page.channels.push(other);
  page.threadingSupported = true;
  page.threads = data.threads;
  page.idempotentPostsSupported = true;
  page.chatProviderName = "Example Chat";
  await signIn(page);
  await showDiscord(page, data.messages);
  await pickThread(page, "main");
  page.replyResponse = errorResponse(502, "chat_error", BRIDGE_FAILED);
  await sendChannel(page, "to Main, failing");
  assert.equal(outgoingRows(page)[0].getAttribute("data-send-state"), "retrying");

  postedAsSent(page);
  await threadBadge(page.el("discord-log").children[1]).click();
  await page.settle();
  await sendChannel(page, "into the thread");
  assert.deepEqual(postedWhere(page), [["to Main, failing", null], ["into the thread", data.threads[0].id]],
    "a thread waited for a message failing on Main");
  await page.el("thread-back").click();
  await page.settle();
  await sendBehind(page, "to Main, behind it");
  assert.equal(page.repliesPosted.length, 2, "a second message to Main went past the failing one");

  page.el("discord-channel").value = other.id;
  await page.el("discord-channel").dispatch("change");
  await page.settle();
  await sendChannel(page, "to another channel");
  assert.equal(page.repliesPosted.length, 3, "another channel waited for a message failing in this one");
  assert.ok(page.repliesPosted[2].path.includes(other.id));

  assert.equal(page.expireTimers(RETRY_FIRST_MS), 1);
  await settleSend(page);
  await settleSend(page);
  assert.deepEqual(sentTexts(page).slice(3), ["to Main, failing", "to Main, behind it"]);
});

// --- auto retry without a tap (`#2614 vibe-talk-send-auto-retry`) ----------------------------------
//
// The owner, 2026-11-30: reading and making several replies, the first hit a transient failure
// and sat waiting for Retry, and the rest queued at the local client rather than going out.
// On a service that honours no key these legs fail on the page before this change: a transient
// failure there left the row to the reader. Every text here is invented.

test("`#2614 vibe-talk-send-auto-retry`: a transient failure retries on its own, its thread drains in order, and another thread never waits", async () => {
  const page = newPage();
  const data = threadData();
  page.threadingSupported = true;
  page.threads = data.threads;
  page.chatProviderName = "Other Chat";
  await signIn(page);
  await showDiscord(page, data.messages);
  await pickThread(page, "main");
  let failed = false;
  page.replyResponse = async (path, options) => {
    const body = JSON.parse(options.body);
    if (!failed && body.text === "first, fails once") {
      failed = true;
      return json(500, { error: "chat_error", detail: "Other Chat message send failed" });
    }
    return json(200, { posted: message({ id: `92614000000000000${page.repliesPosted.length}`,
      content: body.text, ...(body.thread_id ? { thread: { id: body.thread_id, root_message_id: null,
        is_root: false, reply_count: null, reply_count_exact: false } } : {}) }) });
  };
  await sendChannel(page, "first, fails once");
  assert.equal(outgoingRows(page)[0].getAttribute("data-send-state"), "retrying",
    "a transient failure on a service that honours no key waited for a tap");
  await sendBehind(page, "second, same place");
  await sendBehind(page, "third, same place");
  await threadBadge(page.el("discord-log").children[1]).click();
  await page.settle();
  await sendChannel(page, "into the thread");
  assert.deepEqual(postedWhere(page).map(([text]) => text), ["first, fails once", "into the thread"],
    "another thread waited behind the failing head");
  assert.equal(page.expireTimers(RETRY_FIRST_MS), 1, "the failed head was not armed to go again");
  for (let step = 0; step < 4; step += 1) await settleSend(page);
  assert.deepEqual(sentTexts(page),
    ["first, fails once", "into the thread", "first, fails once", "second, same place", "third, same place"],
    "the queue did not drain in order per destination, each exactly once");
  assert.equal(posted(page)[0].idempotency_key, posted(page)[2].idempotency_key,
    "the automatic retry went under another key");
  assert.equal(outgoingRows(page).length, 0, "a row was left waiting for a tap");
});

test("`#2614 vibe-talk-send-auto-retry`: a permanent refusal still stops and asks, and a rate limit retries", async () => {
  const page = await unkeyedChannel();
  page.replyResponse = errorResponse(400, "invalid_request", "the message itself was refused");
  await sendChannel(page, "refused for good");
  assert.equal(outgoingRows(page)[0].getAttribute("data-send-state"), "failed");
  page.expireTimers(60000);
  await settleSend(page);
  assert.equal(page.repliesPosted.length, 1, "a permanent refusal was retried on its own");
  page.replyResponse = errorResponse(429, "rate_limited", "slow down");
  await outgoingRetry(outgoingRows(page)[0]).click();
  await page.settle();
  assert.equal(outgoingRows(page)[0].getAttribute("data-send-state"), "retrying",
    "a 429 waited for a second tap");
  postedAsSent(page);
  assert.equal(page.expireTimers(RETRY_FIRST_MS), 1, "the rate-limited retry was not armed");
  await settleSend(page);
  assert.deepEqual(sentTexts(page), ["refused for good", "refused for good", "refused for good"]);
  assert.equal(outgoingRows(page).length, 0);
});

test("`#2614 vibe-talk-send-auto-retry`: written while the browser reports offline, it is attempted and goes", async () => {
  // `#2730`: the browser's word on the connection can be wrong, so the send is attempted; where
  // the fetch really fails it is held and retried (sync's offline legs), and where the server
  // answers it simply goes, with no tap and no waiting for an `online` event that may not come.
  const page = await unkeyedChannel();
  await page.setOnline(false);
  await sendChannel(page, "written offline");
  assert.deepEqual(sentTexts(page), ["written offline"], "a send the server answered waited for the browser to agree");
  assert.equal(outgoingRows(page).length, 0);
});

test("`#3507 uncertain-send-blocks-later`: an unknown outcome never re-posts on its own, and it doesn't hold its thread either", async () => {
  // `#2614` left this send holding its own thread, so nothing written after it went until the
  // reader adjudicated a row the page itself couldn't. Owner UI P0 item 175 overturns that half
  // alone: the unknown send still never re-posts by itself.
  const page = newPage();
  const data = threadData();
  page.threadingSupported = true;
  page.threads = data.threads;
  page.chatProviderName = "Other Chat";
  await signIn(page);
  await showDiscord(page, data.messages);
  await pickThread(page, "main");
  page.replyResponse = gatewayLost;
  page.outcomeResponse = async () => json(404, { error: "post_unknown", detail: "no record of that post" });
  await sendChannel(page, "lost, maybe posted");
  const lost = outgoingRows(page)[0];
  assert.match(lost.text(),
    /May have posted\. Check the thread, then Retry or Dismiss\. Messages you send after it still go out\./,
    "an unknown outcome was armed to post the same words twice, or still reads as a queue to clear");
  assert.deepEqual(outgoingActions(lost), ["Retry", "Dismiss"],
    "a send that may have landed offers Edit, which would drop its key");
  postedAsSent(page);
  await sendBehind(page, "behind the lost one");
  assert.deepEqual(postedWhere(page).map(([text]) => text), ["lost, maybe posted", "behind the lost one"],
    "a message written after a may-have-posted row waited behind it");
  await threadBadge(page.el("discord-log").children[1]).click();
  await page.settle();
  await sendChannel(page, "into the thread");
  assert.deepEqual(postedWhere(page).map(([text]) => text),
    ["lost, maybe posted", "behind the lost one", "into the thread"],
    "an unknown outcome held another thread, or re-posted itself");
  page.expireTimers(120000);
  await settleSend(page);
  assert.deepEqual(postedWhere(page).map(([text]) => text),
    ["lost, maybe posted", "behind the lost one", "into the thread"],
    "the lost send went again on its own after its wait");
});

test("`#3507 uncertain-send-blocks-later`: messages already queued when the head's answer is lost drain in order, with no tap", async () => {
  const page = await unkeyedChannel();
  const finish = delayedReply(page);
  await sendBehind(page, "A, on the wire");
  await sendBehind(page, "B, written second");
  await sendBehind(page, "C, written third");
  assert.equal(page.repliesPosted.length, 1, "the premise: B and C wait while A is on the wire");
  assert.deepEqual(outgoingRows(page).map((row) => row.getAttribute("data-send-state")),
    ["sending", "queued", "queued"]);
  const key = posted(page)[0].idempotency_key;

  // A gateway answers for the server, and the server has no record of the post: nothing in the
  // page will move A again, so B and C stop waiting for it.
  postedAsSent(page);
  page.outcomeResponse = async () => json(404, { error: "post_unknown", detail: "no record of that post" });
  finish(await gatewayLost());
  await settleSend(page);
  await settleSend(page);
  assert.deepEqual(sentTexts(page), ["A, on the wire", "B, written second", "C, written third"],
    "the queue behind a send that may have posted did not drain in the order written");
  const rows = outgoingRows(page);
  assert.deepEqual(rows.map((row) => row.getAttribute("data-send-state")), ["unconfirmed"],
    "a sent message was left in the outbox, or the uncertain head went with the queue");
  assert.match(rows[0].text(), /May have posted\. Check the thread, then Retry or Dismiss\./);
  page.expireTimers(120000);
  await settleSend(page);
  assert.equal(page.repliesPosted.length, 3, "the uncertain head re-posted on its own");

  // The reader's Retry is an ordinary send on the wire again, so a message written during it
  // waits as it always would: never two POSTs to one destination at once.
  const finishRetry = delayedReply(page);
  void outgoingRetry(rows[0]).click();
  await page.settle();
  await sendBehind(page, "D, written during the Retry");
  assert.equal(page.repliesPosted.length, 4, "a new send went out beside the Retry");
  postedAsSent(page);
  finishRetry(json(200, { posted: message({ id: "9350700000000000002", content: "A, on the wire" }) }));
  await settleSend(page);
  await settleSend(page);
  assert.deepEqual(sentTexts(page),
    ["A, on the wire", "B, written second", "C, written third", "A, on the wire", "D, written during the Retry"]);
  assert.equal(posted(page)[3].idempotency_key, key, "the reader's Retry went under another key");
  assert.equal(outgoingRows(page).length, 0);
});

test("`#3507 uncertain-send-blocks-later`: two uncertain sends in a row hold nothing, and an uncertain remainder doesn't either", async () => {
  const page = await unkeyedChannel();
  page.replyResponse = gatewayLost;
  page.outcomeResponse = async () => json(404, { error: "post_unknown", detail: "no record of that post" });
  await sendChannel(page, "A, maybe posted");
  await sendBehind(page, "B, maybe posted too");
  assert.deepEqual(sentTexts(page), ["A, maybe posted", "B, maybe posted too"],
    "the second send never reached the wire, so it couldn't turn uncertain itself");
  assert.deepEqual(outgoingRows(page).map((row) => row.getAttribute("data-send-state")),
    ["unconfirmed", "unconfirmed"]);
  postedAsSent(page);
  await sendBehind(page, "C, after both");
  assert.deepEqual(sentTexts(page), ["A, maybe posted", "B, maybe posted too", "C, after both"],
    "two uncertain sends held what came after them");

  // A post that landed in part, where the server won't call the remainder resumable: no automatic
  // remainder is armed (the resumable shape, which is armed, still holds its thread — the
  // `#277` continuing-in-a-thread walk below).
  page.replyResponse = async () => json(207, {
    error: "partially_posted", posted: 1, unsent: "the rest of the long one", detail: SLOW_SEND,
    retryable: true, resumable: false,
  });
  await sendChannel(page, "the start of the long one. the rest of the long one");
  const partial = outgoingRows(page).find((row) => row.text().includes("the rest of the long one"));
  assert.equal(partial.getAttribute("data-send-state"), "unconfirmed");
  assert.match(partial.text(),
    /1 part confirmed\. Delivery unconfirmed\. .*Messages you send after it still go out\./,
    "the uncertain remainder doesn't say later messages still go");
  postedAsSent(page);
  await sendBehind(page, "D, after the remainder");
  assert.equal(sentTexts(page).at(-1), "D, after the remainder",
    "an uncertain remainder held the next message to the same place");
  assert.ok(outgoingRows(page).some((row) => row.text().includes("the rest of the long one")),
    "the remainder left the outbox without the reader deciding");
});

test("`#3507 uncertain-send-blocks-later`: an accepted send whose confirmation is still being asked for keeps its place", async () => {
  // The control the change must not break. This head is unconfirmed too, but the page is still
  // moving it — the server accepted the post and a confirmation hold asks again — so passing it
  // would break the order on an ordinary slow confirmation.
  const page = await unkeyedChannel();
  page.replyResponse = async () => json(202, { state: "accepted", server_ms: 3 });
  // The ask fails with a server answer rather than a dead connection: an offline hold would fire
  // on the next real answer of any kind (`#2730`), which is a different walk.
  const answers = [
    async () => json(503, { error: "chat_error", detail: "the outcome could not be read" }),
    async () => json(200, { posted: message({ id: "9350700000000000001", content: "accepted, confirming" }) }),
  ];
  page.outcomeResponse = () => answers.shift()();
  await sendChannel(page, "accepted, confirming");
  assert.equal(outgoingRows(page)[0].getAttribute("data-send-state"), "retrying",
    "the premise: a confirmation hold is armed for the accepted send");
  postedAsSent(page);
  await sendBehind(page, "behind the confirming one");
  assert.deepEqual(sentTexts(page), ["accepted, confirming"],
    "a send the page is still confirming was passed over");
  const behind = outgoingRows(page)[1];
  assert.equal(behind.getAttribute("data-send-state"), "queued");
  assert.match(behind.text(), /“accepted, confirming” goes first, and asks again in \d+ s\./);

  page.expireTimers(RETRY_FIRST_MS);
  await settleSend(page);
  await settleSend(page);
  assert.deepEqual(sentTexts(page), ["accepted, confirming", "behind the confirming one"],
    "the queue didn't drain once the confirmation landed, or the accepted send re-posted");
  assert.equal(outgoingRows(page).length, 0);
});

test("`#3507 uncertain-send-blocks-later`: a confirmation that never settles goes to the reader, and the queue behind it drains", async () => {
  // Its row reads "Confirming… Asking again in 20 s." rather than may-have-posted, but from the
  // reader's seat the pile-up is the owner's item 175 all the same, so the asks are bounded.
  // The outcome route answers 503 every time while everything else the server does works, which
  // is the narrow breakage the old hold kept the destination for. Asks that never reach the
  // server aren't spent, because a budget spent in a tunnel would give up `#2869`'s
  // confirm-on-reconnect; the core walk holds that half, since any stray answer here fires an
  // offline hold (`#2730`).
  const page = await unkeyedChannel();
  const budget = optionalSourceConstant("OUTGOING_CONFIRM_ASKS") ?? 6;
  page.replyResponse = async () => json(202, { state: "accepted", server_ms: 3 });
  page.outcomeResponse = async () =>
    json(503, { error: "chat_error", detail: "the outcome could not be read" });
  await sendChannel(page, "accepted, never confirmed");
  const key = posted(page)[0].idempotency_key;
  assert.equal(outgoingRows(page)[0].getAttribute("data-send-state"), "retrying",
    "the premise: a confirmation hold is armed");
  postedAsSent(page);
  await sendBehind(page, "behind the unconfirmable one");
  assert.deepEqual(sentTexts(page), ["accepted, never confirmed"],
    "the later message went beside a confirmation still inside its budget");
  const asks = () => page.outcomeAsks.filter((ask) => ask.path.endsWith(`wait=${OUTGOING_OUTCOME_WAIT_S}`)).length;

  // Every ask but the one that spends the budget.
  const failures = budget;
  for (let hold = 0; hold < failures - 2; hold += 1) {
    assert.ok(page.expireTimers(retryWait(hold)) >= 1, `confirmation hold ${hold} was not armed`);
    await settleSend(page);
  }
  assert.equal(asks(), failures - 1);
  assert.equal(outgoingRows(page)[0].getAttribute("data-send-state"), "retrying",
    "the confirmation gave up before its budget");
  assert.match(outgoingRows(page)[0].text(), /Confirming… Asking again in \d+ s\./);
  assert.deepEqual(sentTexts(page), ["accepted, never confirmed"],
    "the queue drained while the page was still confirming inside its budget");

  assert.ok(page.expireTimers(retryWait(failures - 2)) >= 1, "the last confirmation hold was not armed");
  await settleSend(page);
  await settleSend(page);
  assert.equal(asks(), failures);
  assert.deepEqual(sentTexts(page), ["accepted, never confirmed", "behind the unconfirmable one"],
    "the queue didn't drain once the confirmation budget was spent, or the accepted send re-posted");
  const rows = outgoingRows(page);
  assert.deepEqual(rows.map((row) => row.getAttribute("data-send-state")), ["unconfirmed"]);
  assert.match(rows[0].text(),
    /May have posted\. Check the thread, then Retry or Dismiss\. Messages you send after it still go out\./,
    "the send the page stopped confirming didn't become the reader's may-have-posted row");
  for (const wait of [0, 1, 2, 3].map(retryWait)) page.expireTimers(wait);
  await settleSend(page);
  assert.equal(asks(), failures, "the page kept asking after giving the row to the reader");
  assert.equal(page.repliesPosted.length, 2, "stopping the asks posted something on its own");

  // The reader's Retry carries the original key, so the server answers it with the post it
  // accepted rather than making a second one.
  await outgoingRetry(rows[0]).click();
  await settleSend(page);
  assert.equal(posted(page)[2].idempotency_key, key, "the Retry after the budget went under another key");
  assert.equal(outgoingRows(page).length, 0);
});

test("`#3507 uncertain-send-blocks-later`: a Retry tapped while a later message is posting waits for the wire", async () => {
  // The reverse of the walk above, where a new send waits behind a Retry already on the wire.
  // Passing an uncertain send over must not put two POSTs to one destination out at once when
  // the reader then decides the uncertain one should go after all.
  const page = await unkeyedChannel();
  page.replyResponse = gatewayLost;
  page.outcomeResponse = async () => json(404, { error: "post_unknown", detail: "no record of that post" });
  await sendChannel(page, "A, maybe posted");
  const key = posted(page)[0].idempotency_key;
  assert.equal(outgoingRows(page)[0].getAttribute("data-send-state"), "unconfirmed");

  const finish = delayedReply(page);
  await sendBehind(page, "B, on the wire");
  assert.equal(page.repliesPosted.length, 2, "the premise: B is posting past the uncertain send");
  assert.deepEqual(outgoingRows(page).map((row) => row.getAttribute("data-send-state")),
    ["unconfirmed", "sending"]);

  void outgoingRetry(outgoingRows(page)[0]).click();
  await page.settle();
  assert.equal(page.repliesPosted.length, 2, "the Retry went out beside the later message");
  const waiting = outgoingRows(page)[0];
  assert.equal(waiting.getAttribute("data-send-state"), "queued");
  assert.match(waiting.text(), /Waiting to send… “B, on the wire” goes first, and is still sending\./,
    "the Retry doesn't say what it waits for");

  postedAsSent(page);
  finish(json(200, { posted: message({ id: "9350700000000000003", content: "B, on the wire" }) }));
  await settleSend(page);
  await settleSend(page);
  assert.deepEqual(sentTexts(page), ["A, maybe posted", "B, on the wire", "A, maybe posted"],
    "the Retry didn't go once the wire was free");
  assert.equal(posted(page)[2].idempotency_key, key, "the waiting Retry went under another key");
  assert.equal(outgoingRows(page).length, 0);
});

test("`#2614 vibe-talk-send-auto-retry`: retrying for minutes says so, by the page clock alone", async () => {
  const page = await unkeyedChannel();
  page.replyResponse = errorResponse(500, "chat_error", "Other Chat message send failed");
  await sendChannel(page, "stuck for minutes");
  await passTime(page, 180000);
  assert.match(outgoingRows(page)[0].text(), /Retrying for \d+ min · .* didn't answer\./,
    "a long stall still read as a fresh failure");
  assert.ok(page.repliesPosted.length > 6, "transient retries stopped at the old count");
});

test("`#277 send-order`: a send put back from Dismiss waits for the one already on its way, never beside it", async () => {
  const page = await keyedChannel();
  page.replyResponse = errorResponse(502, "chat_error", BRIDGE_FAILED);
  await sendChannel(page, "A, dismissed");
  await outgoingDismiss(outgoingRows(page)[0]).click();
  const finish = delayedReply(page);
  await sendBehind(page, "B, on its way");
  assert.equal(page.repliesPosted.length, 2);
  await page.el("undo-send-dismiss").click();
  await page.settle();
  // Back where it was written, before B, with its wait to go again: which runs out while B's POST
  // is still on the wire.
  assert.equal(page.expireTimers(RETRY_FIRST_MS), 1, "Undo did not put back A's wait");
  await page.settle();
  assert.equal(page.repliesPosted.length, 2, "two POSTs to one destination were on the wire at once");
  const held = outgoingRows(page).find((row) => /A, dismissed/.test(row.text()));
  assert.equal(held.getAttribute("data-send-state"), "queued");
  assert.match(held.text(), /Waiting to send… “B, on its way” goes first, and is still sending\./);

  finish(json(200, { posted: message({ id: "9277000000000000099", content: "B, on its way" }) }));
  postedAsSent(page);
  await settleSend(page);
  await settleSend(page);
  assert.deepEqual(sentTexts(page), ["A, dismissed", "B, on its way", "A, dismissed"]);
  assert.equal(posted(page)[2].idempotency_key, posted(page)[0].idempotency_key);
  assert.equal(outgoingRows(page).length, 0);
});

test("`#277 send-order`: an attempt that took longer to fail than its wait goes again after the floor, not a wait more", async () => {
  // A slow bridge: the attempt itself was the wait. Counted from when it started, the next try is
  // due already, and goes after the floor.
  const page = await keyedChannel();
  page.replyResponse = async () => {
    page.setClock(page.clock() + 25000);
    return json(502, { error: "chat_error", detail: SLOW_SEND });
  };
  await sendChannel(page, "slow to fail");
  assert.match(outgoingRows(page)[0].text(), new RegExp(`Retrying in ${RETRY_FLOOR_MS / 1000} s · .* didn't answer\\.`));
  // The next fails at once, and waits its own wait from when it started.
  page.replyResponse = errorResponse(502, "chat_error", BRIDGE_FAILED);
  assert.equal(page.expireTimers(RETRY_FLOOR_MS), 1, "the retry waited more than the floor");
  await settleSend(page);
  assert.equal(page.repliesPosted.length, 2);
  assert.match(outgoingRows(page)[0].text(), new RegExp(`Retrying in ${retryWait(1) / 1000} s · .* didn't answer\\.`));
});

test("`#277 send-order`: the rest of a post continuing in a thread holds a message written into that thread after it", async () => {
  // `#263 post-split-per-provider`: after a 207 the rest goes to the thread the first part started,
  // so a message written into that thread later waits for it, as it would behind one sent there.
  const page = newPage();
  const data = threadData();
  page.threadingSupported = true;
  page.threads = data.threads;
  page.idempotentPostsSupported = true;
  page.chatProviderName = "Example Chat";
  await signIn(page);
  await showDiscord(page, data.messages);
  await pickThread(page, "main");
  const thread = data.threads[0].id;
  page.replyResponse = async () => json(207, {
    error: "partially_posted", posted: 1, unsent: "the rest of A", detail: SLOW_SEND, retryable: true,
    resumable: true, thread_id: thread,
  });
  await sendChannel(page, "the start of A. the rest of A");
  assert.equal(savedOutgoing(page)[0].continueIn, thread);

  postedAsSent(page);
  await threadBadge(page.el("discord-log").children[1]).click();
  await page.settle();
  await sendBehind(page, "B, into the thread");
  assert.equal(page.repliesPosted.length, 1, "B went into the thread ahead of the rest of A");
  const behind = outgoingRows(page).find((row) => row.text().includes("B, into the thread"));
  assert.match(behind.text(), /Waiting to send… “the rest of A” goes first, and goes again in/);

  assert.ok(page.expireTimers(RETRY_FIRST_MS) >= 1, "the rest of A was not armed to go again");
  await settleSend(page);
  await settleSend(page);
  assert.deepEqual(postedWhere(page).slice(1), [["the rest of A", thread], ["B, into the thread", thread]]);
});

test("`#277 send-order`: a send put back goes where it was written and holds what came after it, and one dismissed while it waited to go again stays unconfirmed", async () => {
  const page = await keyedChannel();
  page.replyResponse = errorResponse(403, "refused", "You cannot post to this channel.");
  await sendChannel(page, "W, refused first");
  await outgoingDismiss(outgoingRows(page)[0]).click();
  await page.settle();
  page.setClock(page.clock() + 2000);
  page.replyResponse = errorResponse(502, "chat_error", BRIDGE_FAILED);
  await sendChannel(page, "V, lost second");
  assert.equal(outgoingRows(page)[0].getAttribute("data-send-state"), "retrying");

  // Undo puts W back where it was written, before V, so V going again waits behind it.
  await page.el("undo-send-dismiss").click();
  await page.settle();
  const rowWith = (text) => outgoingRows(page).find((row) => row.text().includes(text));
  assert.deepEqual(outgoingRows(page).map((row) => row.text().includes("W, refused first")), [true, false],
    "W was not put back where it was written");
  // Not awaited: the attempt it starts is over only once V has gone, and V waits behind W.
  outgoingRetry(rowWith("V, lost second")).click();
  await page.settle();
  assert.equal(page.repliesPosted.length, 2, "V went again past a message written before it");
  const waiting = rowWith("V, lost second");
  assert.equal(waiting.getAttribute("data-send-state"), "queued");
  assert.match(waiting.text(), /“W, refused first” goes first, and was not sent\. Retry, Edit or Dismiss it to let this one go\./);
  assert.deepEqual(outgoingActions(waiting), ["Dismiss"], "a message that may have landed offers Edit");

  // Dismissed while it waited, after a try that may have landed: kept as unconfirmed, never as unsent.
  await outgoingDismiss(waiting).click();
  page.expireTimers(SEND_UNDO_MS);
  await page.settle();
  await (await putBackOf(page, dismissedItems(page).find((item) => item.text().includes("V, lost second")))).click();
  await page.settle();
  const back = rowWith("V, lost second");
  assert.equal(back.getAttribute("data-send-state"), "unconfirmed");
  assert.match(back.text(), /Delivery unconfirmed\. Retrying cannot post it twice\. Messages you send after it still go out\. Dismissed while it waited its turn to go again, after a try whose delivery was not confirmed\./);
  assert.doesNotMatch(back.text(), /so it was not sent/);
  assert.deepEqual(outgoingActions(back), ["Retry", "Dismiss"]);
  assert.equal(page.repliesPosted.length, 2, "putting it back sent it");
});

// --- a confirmed send's receipt goes (#500 sent-receipts-pile-up) ---------------------------------------
//
// The owner, 2026-10-24, on Slack in the Threads view on a desk: "Some weird bug where messages I sent stack
// up in the 'Sent.' cards at the bottom of the screen, and they survive even the page restart." Five
// "You · Reply … Sent." receipts of thread replies, each with its Thread chip, at the foot of the cards over
// the main channel's box, long after they posted. A receipt went only once a READ carried its reply
// (`#466 reply-promotes-thread`), and none of this view's reads carries a thread's replies; and it was
// saved, so every reload drew it again.

const SENT_RECEIPT_MS = sourceConstant("SENT_RECEIPT_MS");

/** The Threads view as the owner had it: Main channel among the cards, every thread unpacked. */
async function ownersCards(storage = new Map()) {
  const data = parityData({ long: false });
  const page = newPage(new Map([[UNPACK_STORAGE, "unpacked"], [THREADS_MAIN_STORAGE, "on"], ...storage]));
  page.threadingSupported = true;
  page.threads = data.threads;
  page.messages = data.messages;
  const server = forwardTimeline(page);
  for (const id of ["700", "701", "702", "704", "705", "706"]) page.dealtWith.add(id);
  await signIn(page);
  await showDiscord(page, data.messages);
  await pickThread(page, "threads");
  await page.settle();
  return { page, data, server };
}

/** Reply `text` on message `id` from the box under its unpacked row; the server posts it in that thread. */
async function replyFromCards(page, server, data, id, text, postedId) {
  const answered = data.messages.find((m) => m.id === id);
  const mine = message({ id: postedId, content: text, reply_to: id,
    thread: { ...answered.thread, is_root: false, reply_count: null, reply_count_exact: false } });
  page.replyResponse = async () => json(200, { posted: server.post(mine) });
  await replyButton(unpackedRow(page, id)).click();
  await page.settle();
  assert.ok(replyInStream(page), `Reply on ${id} did not open among the cards`);
  await page.el("reply-text").setValue(text);
  await page.el("reply-send").click();
  await page.settle();
  await deliver(page, page.stream(), sseMessage(mine, { self_posted: true }));
  await page.settle();
  return mine;
}

/** The receipts drawn anywhere — at the foot, or in place under a row — that say `text`, by their state. */
const receiptsSaying = (page, text) => [...outgoingRows(page), ...inPlaceRows(page, "side-list")]
  .filter((li) => li.text().includes(text)).map((li) => li.getAttribute("data-send-state"));

test("a sent-receipt timer firing before its deadline rechecks the same deadline", async () => {
  const { page, data, server } = await ownersCards();
  const posted = await replyFromCards(page, server, data, "703", "receipt with an early timer", "7989");
  // `#2691`: the thread stays unpacked and the reply stands in its block, where no receipt
  // is drawn beside it (`#491`). Pack it by its own card, so the receipt is the only saying.
  await cardOf(page, "spaces/A/threads/sum").click();
  await page.settle();
  const confirmed = page.clock();
  page.setClock(confirmed + SENT_RECEIPT_MS - 1);
  page.expireTimers(SENT_RECEIPT_MS);
  await page.settle();
  assert.deepEqual(receiptsSaying(page, posted.content), ["sent"], "the receipt retired before its deadline");
  page.setClock(confirmed + SENT_RECEIPT_MS);
  assert.ok(page.expireTimers(1) > 0, "the early timer postponed its next check to the ten-minute grace");
  await page.settle();
  assert.deepEqual(receiptsSaying(page, posted.content), [], "the receipt survived its showing deadline");
});

test("`#500 sent-receipts-pile-up`: thread replies sent from the cards say Sent for a while, then go; none is saved, and a reload draws none while the replies stay", async () => {
  const { page, data, server } = await ownersCards();
  // The first reply: its thread is read now, so the reply is drawn nowhere in the view.
  const first = await replyFromCards(page, server, data, "703", "first answer from the cards", "7990");
  // The second, from the same thread, still unpacked: no state packs a thread for
  // becoming read any more (`#2691`).
  const second = await replyFromCards(page, server, data, "707", "second answer from the cards", "7991");
  // Packed, so neither reply stands in a block and each receipt is the only saying (`#2691`:
  // while a reply stands drawn in its thread, no receipt is drawn beside it, `#491`).
  await page.el("side-unpack").click(); // Unpacked -> Pack all
  await page.settle();
  // Said, for the reader, with the thread it went into.
  assert.deepEqual(receiptsSaying(page, first.content), ["sent"], "the first reply said nothing of being sent");
  assert.deepEqual(receiptsSaying(page, second.content), ["sent"], "the second reply said nothing of being sent");
  const shown = outgoingRows(page).find((li) => li.text().includes(first.content));
  assert.equal(threadBadge(shown)?.textContent, "Thread", "the receipt does not lead to the thread its reply is in");
  assert.deepEqual(savedOutgoing(page), [], "a confirmed send was saved, for a reload to draw again");
  // No read of this view carries either reply. Before the fix the receipts stayed for good.
  await passTime(page, SENT_RECEIPT_MS);
  assert.deepEqual(receiptsSaying(page, first.content), [], "the first reply's receipt outlived its showing");
  assert.deepEqual(receiptsSaying(page, second.content), [], "the second reply's receipt outlived its showing");
  assert.deepEqual(savedOutgoing(page), []);
  // The replies themselves are held, and drawn in their threads.
  await pickThread(page, `thread:${data.threads[0].id}`);
  await page.settle();
  assert.ok(shownIds(page).includes(first.id), "the first reply went with its receipt");
  await pickThread(page, "threads");
  await page.settle();
  // A reload: nothing to draw again, and the replies still in their threads.
  const again = reloadWith(new Map(page.storage), page.messages, (p) => {
    p.threadingSupported = true;
    p.threads = page.threads;
    forwardTimeline(p);
  });
  await signIn(again);
  await reopenedChannel(again);
  assert.equal(again.el("thread-select").value, "threads", "the reload did not come back to the Threads view");
  assert.deepEqual([...receiptsSaying(again, first.content), ...receiptsSaying(again, second.content)], [],
    "a reload drew a receipt again");
  await pickThread(again, `thread:${data.threads[1].id}`);
  await again.settle();
  assert.ok(shownIds(again).includes(second.id), "the second reply is not in its thread after the reload");
});

test("`#500 sent-receipts-pile-up`: the receipts an earlier build saved for sends long confirmed are dropped on load, and an unsent one is kept", async () => {
  // As the owner's device holds them: thread replies, each "sent", with its server parts, and nothing
  // saying when it was confirmed.
  const data = parityData({ long: false });
  const pile = ["703", "707", "703"].map((answers, at) => {
    const answered = data.messages.find((m) => m.id === answers);
    const part = message({ id: `7980${at}`, content: `an old answer ${at}`, reply_to: answers,
      thread: { ...answered.thread, is_root: false } });
    return { id: `outgoing-old-${at}`, channel: CHANNEL.id, text: part.content, remaining: part.content,
      state: "sent", threadId: answered.thread.id, replyTo: answers, originView: "main", createdAt: 1,
      postedCount: 0, parts: [part], observedParts: [], detail: "" };
  });
  const unsent = { id: "outgoing-not-sent", channel: CHANNEL.id, text: "still to go", remaining: "still to go",
    state: "failed", threadId: null, replyTo: null, createdAt: 1, postedCount: 0, parts: [], observedParts: [],
    detail: "refused" };
  const { page } = await ownersCards(new Map([["vibe-talk.outgoing-messages", JSON.stringify([...pile, unsent])]]));
  for (const entry of pile) {
    assert.deepEqual(receiptsSaying(page, entry.text), [], `the old receipt "${entry.text}" was drawn again`);
  }
  assert.deepEqual(savedOutgoing(page).map((entry) => entry.id), ["outgoing-not-sent"],
    "the saved outbox still holds the confirmed sends, or lost the one not sent");
  assert.deepEqual(receiptsSaying(page, "still to go"), ["failed"], "the send not sent is not offered again");
});

test("`#500 sent-receipts-pile-up`: a reply sent from the box under an unpacked row is drawn there while it goes, not at the foot of the cards", async () => {
  const { page, data, server } = await ownersCards(new Map([[UNPACK_STORAGE, "on"]]));
  const finish = delayedReply(page);
  const answered = data.messages.find((m) => m.id === "707");
  await replyButton(unpackedRow(page, "707")).click();
  await page.settle();
  await page.el("reply-text").setValue("on its way from the cards");
  const sent = page.el("reply-send").click();
  await page.settle();
  const placed = inPlaceRows(page, "side-list").filter((li) => li.text().includes("on its way from the cards"));
  assert.deepEqual(placed.map((li) => li.getAttribute("data-send-state")), ["sending"],
    "the reply going is not drawn under the row it answers");
  assert.deepEqual(page.el("outgoing-log").children.filter((li) => li.text().includes("on its way from the cards")), [],
    "the reply going is drawn at the foot of the cards as well");
  assert.ok(unpackedRow(page, "707").hasAttribute("data-outgoing-anchor"), "the row answered keeps no room under it");
  const mine = message({ id: "7992", content: "on its way from the cards", reply_to: "707",
    thread: { ...answered.thread, is_root: false, reply_count: null, reply_count_exact: false } });
  finish(json(200, { posted: server.post(mine) }));
  await sent;
  await page.settle();
  // Drawn among the cards now, in its thread: nothing more to stand in for (`#491`).
  assert.deepEqual(receiptsSaying(page, "on its way from the cards"), [], "the reply is drawn twice once sent");
});

test("`#500 sent-receipts-pile-up`: a reload in the grace keeps a reply the server does not list yet, its receipt no longer saved to draw it", async () => {
  // From review: the saved receipt was what drew the page's own post after a reload whose first read
  // came from older state. The post is kept now as the page that sent it kept it (`ownPostStands`).
  const run = async (forget) => {
    const { page, data } = await freshMessagePage((p) => { p.repliesInThread = true; });
    const mine = message({ id: "9500000000000000001", content: "said just before a reload",
      thread: { id: data.lone.id, root_message_id: "210", is_root: false, reply_count: null, reply_count_exact: false } });
    // Posted, but the service's reads do not show it yet, before the reload or after it.
    page.replyResponse = async () => json(200, { posted: mine, parts: [mine] });
    await replyButton(rowOf(page, "210")).click();
    await page.el("reply-text").setValue("said just before a reload");
    await page.el("reply-send").click();
    await page.settle();
    assert.ok(shownIds(page).includes(mine.id), "the premise: the reply is drawn as it is sent");
    assert.deepEqual(savedOutgoing(page), [], "a confirmed send was saved");
    const store = new Map(page.storage);
    if (forget) store.delete("vibe-talk.own-posts");
    const again = reloadWith(store, page.messages, (p) => {
      p.threadingSupported = true;
      p.threads = data.threads;
      p.repliesInThread = true;
      threadedService(p);
    });
    await signIn(again);
    await reopenedChannel(again);
    await reReadChannel(again);
    return shownIds(again).includes(mine.id);
  };
  assert.equal(await run(false), true, "a read from older state took the reply out after a reload");
  // Negative control: without what the page saved of its own posts, the same read takes it out.
  assert.equal(await run(true), false, "the premise: the reload's reads would take the reply out");
});

test("`#492 threads-row-widths`: an unpacked thread's rows reach the card's right edge, the owner's half an inset narrower, the reply as wide", () => {
  // The owner, 2026-10-22: the thread's rows came in on the right, his own were the wider ones, and the
  // reply box was wider than the rows it posts among. Chromium measures it; this pins the rules.
  const rows = cssBlock("#side-cards > li.discord-message.unpack-row[data-who]");
  assert.match(rows, /margin-right:\s*0;/, "an unpacked row keeps a right inset");
  assert.match(rows, /--row-inset-right:\s*0px/, "a line on an unpacked row stops short of the list's right edge");
  const own = cssBlock('#side-cards > li.discord-message.unpack-row[data-who="me"]:not([data-read-run="head"])');
  // `#524 thread-bridge-even-connectors`: the owner's rows begin at the thread's one left edge,
  // their narrowness the room they stop short on the right, so every connector is one length.
  assert.match(own, /margin-left:\s*var\(--unpack-row-left\);/,
    "the owner's unpacked rows do not begin at the thread's left edge");
  assert.match(own, /margin-right:\s*calc\(min\(15%, 6rem\) \/ 2\);/,
    "the owner's unpacked rows are not half the old inset narrower");
  assert.match(cssBlock("#side-list"), /--unpack-row-left:\s*calc\(var\(--speaker-inset\) \/ 2 \+ var\(--reply-gutter\)\)/,
    "the thread's indent is not the stack's own");
  assert.match(cssBlock("#side-list:has(> #side-cards > li.unpack-row[data-inline-reply]) > #side-reply[data-anchored]"),
    /left:\s*calc\(anchor\(--inline-reply-list left\) \+ var\(--unpack-row-left\)\)/,
    "a reply under an unpacked row is not as wide as the thread's rows");
  // The spine stays one line, and no bridge piece reaches further for the owner's rows.
  assert.equal(cssRules(CSS, '#side-cards > li.discord-message.unpack-row[data-who="me"]:not([data-read-run="head"]) > .reply-bridge').length,
    0, "the owner's unpacked rows still carry a wider bridge piece");
});

test("`#407 unpack-row-parity`: n goes to the next unread message over unpacked cards, a card standing for its unread replies", async () => {
  const { page } = await parityPage({ long: false });
  const area = page.el("side-scroll");
  area.focus();
  await mouseOnto(page, unpackedRow(page, "700"));
  await pressHere(page, "n");
  assert.equal(heldRow(page), "703", "n did not skip the read rows to the unread reply");
});

// --- one post per message, whatever the provider ------------------------------------------------
//
// `#448 send-dedupe`. The owner sent a long message to a Slack channel; it was cut in three parts and
// took twelve seconds. "That long message appeared to fail to send the first time, and then on retry
// appeared to succeed, but apparently that caused message duplication." The server now remembers each
// keyed post itself, and the page asks it what became of a send whose answer was lost before deciding
// anything. The provider name and every text here are invented.

const OUTGOING_PROGRESS_MS = sourceConstant("OUTGOING_PROGRESS_MS");
const OUTGOING_OUTCOME_WAIT_S = sourceConstant("OUTGOING_OUTCOME_WAIT_S");

/** A signed-in channel on a provider that promises nothing per key, as Slack does. */
async function unkeyedChannel() {
  const page = newPage();
  page.chatProviderName = "Other Chat";
  await signIn(page);
  await showDiscord(page, []);
  return page;
}

const gatewayLost = async () => ({ ok: false, status: 504, text: async () => "<html>Gateway Timeout</html>" });
const threeParts = (texts) => texts.map((content, at) => message({ id: `944800000000000000${at + 1}`, content }));

test("`#448 send-dedupe`: a send whose answer a gateway lost is confirmed from the server and never posted again", async () => {
  const page = await unkeyedChannel();
  const parts = threeParts(["part one. ", "part two. ", "part three"]);
  page.replyResponse = gatewayLost;
  page.outcomeResponse = async () => json(200, { posted: parts[0], parts });
  await sendChannel(page, "part one. part two. part three");
  assert.equal(page.repliesPosted.length, 1, "the page posted the message again");
  assert.equal(page.outcomeAsks.length, 1, "the page did not ask what became of the send");
  const asked = page.outcomeAsks[0];
  assert.match(asked.path, new RegExp(`/reply/outcome\\?wait=${OUTGOING_OUTCOME_WAIT_S}$`));
  assert.deepEqual(asked.body, posted(page)[0], "the ask did not name the post that was sent");
  assert.ok(asked.body.idempotency_key, "a send to a provider that promises nothing went without its key");
  assert.equal(outgoingRows(page).length, 0, `the send was left as a row: ${outgoingRows(page)[0]?.text()}`);
  assert.deepEqual(shownIds(page), parts.map((part) => part.id), "the parts the server posted are not drawn");
  page.expireTimers(60000);
  await settleSend(page);
  assert.equal(page.repliesPosted.length, 1, "something sent it again later");
});

test("`#448 send-dedupe`: a lost answer for a post still landing says which part is going, then Sent", async () => {
  const page = await unkeyedChannel();
  const parts = threeParts(["part one. ", "part two. ", "part three"]);
  page.replyResponse = gatewayLost;
  let finish;
  const answers = [
    async () => json(202, { state: "posting", posted: 1, parts: 3 }),
    () => new Promise((resolve) => { finish = resolve; }),
  ];
  page.outcomeResponse = () => answers.shift()();
  page.el("channel-compose-text").setValue("part one. part two. part three");
  const sent = page.el("channel-send").click();
  await page.settle();
  await page.settle();
  const row = outgoingRows(page)[0];
  assert.equal(row.getAttribute("data-send-state"), "sending");
  assert.match(row.text(), /Posting part 2 of 3…/);
  assert.equal(outgoingRetry(row), undefined, "a send still going offered Retry");
  finish(json(200, { posted: parts[0], parts }));
  await sent;
  await page.settle();
  assert.equal(page.repliesPosted.length, 1);
  assert.equal(page.outcomeAsks.length, 2);
  assert.equal(outgoingRows(page).length, 0);
});

test("`#448 send-dedupe`: a slow send says which part is being posted while its POST is on the wire", async () => {
  const page = await unkeyedChannel();
  const parts = threeParts(["part one. ", "part two. ", "part three"]);
  const finish = delayedReply(page);
  let progress = { state: "posting", posted: 0, parts: 3 };
  page.outcomeResponse = async () => json(202, progress);
  page.el("channel-compose-text").setValue("part one. part two. part three");
  const sent = page.el("channel-send").click();
  await page.settle();
  assert.match(outgoingRows(page)[0].text(), /^You.*Sending…✓✓$/, "the row claimed progress before any was known");
  assert.equal(page.expireTimers(OUTGOING_PROGRESS_MS), 1, "no ask of how far it has got was armed");
  await page.settle();
  assert.match(outgoingRows(page)[0].text(), /Posting part 1 of 3…/);
  progress = { state: "posting", posted: 2, parts: 3 };
  page.expireTimers(OUTGOING_PROGRESS_MS);
  await page.settle();
  assert.match(outgoingRows(page)[0].text(), /Posting part 3 of 3…/);
  assert.match(page.outcomeAsks[0].path, /\/reply\/outcome\?wait=0$/);
  assert.equal(page.outcomeAsks[0].body.idempotency_key, posted(page)[0].idempotency_key);
  finish(json(200, { posted: parts[0], parts }));
  await sent;
  await page.settle();
  const asks = page.outcomeAsks.length;
  page.expireTimers(OUTGOING_PROGRESS_MS);
  await page.settle();
  assert.equal(page.outcomeAsks.length, asks, "the page kept asking after the send was over");
  assert.equal(page.repliesPosted.length, 1);
  assert.equal(outgoingRows(page).length, 0);
});

test("`#448 send-dedupe`: Retry of a send the server has no record of carries the same key; a new message a new one", async () => {
  const page = await unkeyedChannel();
  page.replyResponse = async () => ({ ok: false, status: 502, text: async () => "<html>Bad Gateway</html>" });
  await sendChannel(page, "the same words");
  const row = outgoingRows(page)[0];
  assert.equal(row.getAttribute("data-send-state"), "unconfirmed");
  assert.match(row.text(), /May have posted\. Check the thread, then Retry or Dismiss\./);
  assert.equal(page.outcomeAsks.length, 1, "the page did not ask before leaving it to the reader");
  page.expireTimers(60000);
  await settleSend(page);
  assert.equal(page.repliesPosted.length, 1, "a send nobody can vouch for went again on its own");
  page.replyResponse = sentOk;
  await outgoingRetry(row).click();
  await settleSend(page);
  assert.equal(page.repliesPosted.length, 2);
  assert.deepEqual(posted(page)[1], posted(page)[0], "Retry was not the same request under the same key");
  // The same words written again are another message: a new key, and the server posts it.
  await sendChannel(page, "the same words");
  assert.equal(page.repliesPosted.length, 3);
  assert.equal(posted(page)[2].text, "the same words");
  assert.notEqual(posted(page)[2].idempotency_key, posted(page)[0].idempotency_key);
});

test("`#2869 vibe-talk-sends-not-stuck-offline`: an accepted send whose confirmation is lost asks again on its own and never re-posts", async () => {
  const page = await unkeyedChannel();
  const part = message({ id: "9448000000000000011", content: "accepted, then silence" });
  // Phase one answers accepted; the confirmation asks cannot reach the server twice, then it answers.
  page.replyResponse = async () => json(202, { state: "accepted", server_ms: 3 });
  const answers = [
    async () => { throw new TypeError("Failed to fetch"); },
    async () => { throw new TypeError("Failed to fetch"); },
    async () => json(200, { posted: part, parts: [part] }),
  ];
  page.outcomeResponse = () => answers.shift()();
  const asks = () => page.outcomeAsks.filter((ask) => ask.path.endsWith(`wait=${OUTGOING_OUTCOME_WAIT_S}`)).length;
  await sendChannel(page, "accepted, then silence");
  assert.equal(page.repliesPosted.length, 1, "the accepted send was posted again");
  assert.equal(asks(), 1, "the page did not ask what became of the accepted send");
  const row = outgoingRows(page)[0];
  assert.equal(row.getAttribute("data-send-state"), "retrying", "an accepted send with no confirmation stopped for a tap");
  assert.match(row.text(), /Offline\. Confirming in 3 s\./, "the row did not say it asks again on its own");
  page.expireTimers(RETRY_FIRST_MS);
  await settleSend(page);
  assert.equal(asks(), 2, "the confirmation was not asked again on its wait");
  assert.equal(page.repliesPosted.length, 1, "asking again posted the send again");
  page.expireTimers(retryWait(1));
  await settleSend(page);
  assert.equal(asks(), 3, "the second confirmation wait did not ask");
  assert.equal(page.repliesPosted.length, 1, "the settled send was posted again");
  assert.equal(outgoingRows(page).length, 0, "the settled send was left as a row");
  assert.deepEqual(shownIds(page), [part.id], "the part the server posted is not drawn");
});

test("`#2869 vibe-talk-sends-not-stuck-offline`: an accepted send the server then says failed goes again once under its key", async () => {
  const page = await unkeyedChannel();
  let replies = 0;
  page.replyResponse = async (path, options) => {
    replies += 1;
    return replies === 1 ? json(202, { state: "accepted", server_ms: 3 }) : sentOk(path, options);
  };
  const answers = [
    async () => { throw new TypeError("Failed to fetch"); },
    async () => json(200, { state: "failed", detail: "the chat service refused it" }),
  ];
  page.outcomeResponse = () => answers.shift()();
  await sendChannel(page, "accepted, then refused upstream");
  assert.equal(page.repliesPosted.length, 1);
  page.expireTimers(RETRY_FIRST_MS);
  await settleSend(page);
  // The failed answer is a positive not-posted: the send goes again on its own, once, same key.
  assert.equal(page.repliesPosted.length, 1, "the failed answer re-posted at once instead of on its wait");
  page.expireTimers(RETRY_FIRST_MS);
  await settleSend(page);
  assert.equal(page.repliesPosted.length, 2, "the send the server said failed never went again");
  assert.deepEqual(posted(page)[1], posted(page)[0], "the re-post was not the same request under the same key");
  assert.equal(outgoingRows(page).length, 0);
});

test("`#2869 vibe-talk-sends-not-stuck-offline`: an accepted send the server has no record of stops asking and waits for the reader", async () => {
  const page = await unkeyedChannel();
  page.replyResponse = async () => json(202, { state: "accepted", server_ms: 3 });
  const answers = [
    async () => { throw new TypeError("Failed to fetch"); },
    async () => json(404, { error: "post_unknown", detail: "no record of that post" }),
  ];
  page.outcomeResponse = () => answers.shift()();
  const asks = () => page.outcomeAsks.filter((ask) => ask.path.endsWith(`wait=${OUTGOING_OUTCOME_WAIT_S}`)).length;
  await sendChannel(page, "accepted, then forgotten");
  page.expireTimers(RETRY_FIRST_MS);
  await settleSend(page);
  const row = outgoingRows(page)[0];
  assert.match(row.text(), /May have posted\. Check the thread, then Retry or Dismiss\./,
    "a send the server cannot vouch for was left asking or re-posting on its own");
  page.expireTimers(120000);
  await settleSend(page);
  assert.equal(asks(), 2, "the page kept asking after the server said it has no record");
  assert.equal(page.repliesPosted.length, 1, "the forgotten send went again on its own");
});

test("`#2869` leg A: a lost answer the same server process says it never received goes again on its own", async () => {
  const page = await unkeyedChannel();
  let replies = 0;
  page.replyResponse = async (path, options) => {
    replies += 1;
    return replies === 1 ? gatewayLost() : sentOk(path, options);
  };
  page.outcomeResponse = async () => json(404, {
    error: "post_unknown", detail: "no record of that post", boot_id: "boot-1", never_received: true,
  });
  await sendChannel(page, "never arrived");
  const row = outgoingRows(page)[0];
  assert.equal(row.getAttribute("data-send-state"), "retrying",
    "a post the server proved it never received waited for a tap");
  assert.doesNotMatch(row.text(), /May have posted/, "a proven never-received post said it may have posted");
  page.expireTimers(RETRY_FIRST_MS);
  await settleSend(page);
  assert.equal(page.repliesPosted.length, 2, "the proven never-received send did not go again");
  assert.equal(posted(page)[1].text, "never arrived");
  assert.equal(posted(page)[1].idempotency_key, posted(page)[0].idempotency_key);
  assert.equal(outgoingRows(page).length, 0);
});

test("`#2869` leg A: a no-record answer from a restarted server proves nothing and waits for the reader", async () => {
  const page = await unkeyedChannel();
  page.replyResponse = gatewayLost;
  // The answering process is not the one the attempt posted to: it restarted meanwhile, so its
  // never_received speaks of itself alone and the post may sit in its predecessor's record.
  page.outcomeResponse = async () => json(404, {
    error: "post_unknown", detail: "no record of that post", boot_id: "boot-2", never_received: true,
  });
  await sendChannel(page, "maybe posted before the restart");
  assert.match(outgoingRows(page)[0].text(), /May have posted\. Check the thread, then Retry or Dismiss\./,
    "a restarted server's no-record answer was taken as proof");
  page.expireTimers(120000);
  await settleSend(page);
  assert.equal(page.repliesPosted.length, 1, "the send went again on a restarted server's word");
});

test("`#2869` leg A: a marker without the attempt's boot, and this boot without the marker, both prove nothing", async () => {
  for (const body of [
    { error: "post_unknown", detail: "no record of that post", never_received: true },
    { error: "post_unknown", detail: "no record of that post", boot_id: "boot-1" },
  ]) {
    const page = await unkeyedChannel();
    page.replyResponse = gatewayLost;
    page.outcomeResponse = async () => json(404, body);
    await sendChannel(page, "unproven either way");
    assert.match(outgoingRows(page)[0].text(), /May have posted/,
      `a partial proof was taken as whole: ${JSON.stringify(body)}`);
    page.expireTimers(120000);
    await settleSend(page);
    assert.equal(page.repliesPosted.length, 1, `a partial proof re-posted: ${JSON.stringify(body)}`);
  }
});

test("`#2869` leg A: an older server naming no boot leaves a lost send to the reader", async () => {
  const page = newPage();
  page.chatProviderName = "Other Chat";
  page.bootId = undefined;
  await signIn(page);
  await showDiscord(page, []);
  page.replyResponse = gatewayLost;
  page.outcomeResponse = async () => json(404, {
    error: "post_unknown", detail: "no record of that post", boot_id: "boot-1", never_received: true,
  });
  await sendChannel(page, "sent to an older server");
  assert.match(outgoingRows(page)[0].text(), /May have posted/,
    "a boot the attempt never recorded was taken as proof");
  page.expireTimers(120000);
  await settleSend(page);
  assert.equal(page.repliesPosted.length, 1);
});

test("`#2869` leg A: a confirmation ask that proves the post never arrived posts it, without a tap", async () => {
  const page = await unkeyedChannel();
  let replies = 0;
  page.replyResponse = async (path, options) => {
    replies += 1;
    return replies === 1 ? json(202, { state: "accepted", server_ms: 3 }) : sentOk(path, options);
  };
  const answers = [
    async () => { throw new TypeError("Failed to fetch"); },
    async () => json(404, {
      error: "post_unknown", detail: "no record of that post", boot_id: "boot-1", never_received: true,
    }),
  ];
  page.outcomeResponse = () => answers.shift()();
  await sendChannel(page, "accepted, then proven never received");
  assert.equal(page.repliesPosted.length, 1, "the accepted send was posted again before any proof");
  page.expireTimers(RETRY_FIRST_MS);
  await settleSend(page);
  assert.equal(page.repliesPosted.length, 2, "the proven never-received send was not posted by its confirmation ask");
  assert.deepEqual(posted(page)[1], posted(page)[0], "the re-post was not the same request under the same key");
  assert.equal(outgoingRows(page).length, 0);
});

test("`#448 send-dedupe`: where a send goes is frozen by its first attempt, so a retry after its reply was moved into a thread asks for the same post", async () => {
  // A page that draws a reply into the thread it starts before the server's copy arrives (the
  // reply-promotes-thread work) may rewrite the entry from "reply to X" to "thread X". The key names
  // the post, and the retry must ask for the post the first attempt made, where it made it.
  const page = newPage();
  page.chatProviderName = "Other Chat";
  page.messages = [message({ id: "210", content: "nobody has answered this" })];
  await signIn(page);
  await openReplyOn(page, page.messages);
  page.replyResponse = async () => ({ ok: false, status: 502, text: async () => "<html>Bad Gateway</html>" });
  await page.el("reply-text").setValue("an answer");
  await page.el("reply-send").click();
  await page.settle();
  const first = posted(page)[0];
  assert.equal(first.reply_to, "210");
  assert.equal(savedOutgoing(page)[0].state, "unconfirmed");
  // The promotion, as a later page would make it, written where a reload reads it.
  const saved = savedOutgoing(page);
  Object.assign(saved[0], { replyTo: null, threadId: "210" });
  const store = new Map(page.storage);
  store.set("vibe-talk.outgoing-messages", JSON.stringify(saved));
  const again = reloadWith(store, page.messages);
  await signIn(again);
  await reopenedChannel(again);
  again.replyResponse = sentOk;
  await outgoingRetry(outgoingRows(again)[0]).click();
  await settleSend(again);
  assert.deepEqual(posted(again)[0], first, "the retry asked for the post somewhere else");
});

test("`#448 send-dedupe`: a gateway's JSON 5xx is a lost answer too, and the server is asked", async () => {
  const page = await unkeyedChannel();
  const parts = threeParts(["one. ", "two"]).slice(0, 2);
  page.replyResponse = async () => json(504, { message: "upstream timed out" });
  page.outcomeResponse = async () => json(200, { posted: parts[0], parts });
  await sendChannel(page, "one. two");
  assert.equal(page.outcomeAsks.length, 1, "a JSON gateway page was taken for the server's answer");
  assert.equal(page.repliesPosted.length, 1);
  assert.equal(outgoingRows(page).length, 0);
});

test("`#448 send-dedupe`: an ask that never answers ends, and the send is left unconfirmed rather than stuck", async () => {
  const page = await unkeyedChannel();
  page.replyResponse = gatewayLost;
  page.outcomeResponse = () => new Promise(() => {});
  page.el("channel-compose-text").setValue("down a dead connection");
  const sent = page.el("channel-send").click();
  await page.settle();
  // `#3471 provider-name-from-backend`: this fixture's backend calls itself Other Chat, and
  // the row used to say Slack anyway, because the words hard-coded that name.
  assert.match(outgoingRows(page)[0].text(), /Other Chat is slow to confirm…/);
  page.expireTimers((OUTGOING_OUTCOME_WAIT_S + 10) * 1000);
  await sent;
  await page.settle();
  const row = outgoingRows(page)[0];
  assert.equal(row.getAttribute("data-send-state"), "unconfirmed", "the send stayed on an ask that never answered");
  assert.equal(page.repliesPosted.length, 1);
});

test("`#3471 provider-name-from-backend`: a slow confirmation names the channel's own service, on Discord and Slack alike", async () => {
  // One server reading both, as the owner's does: the deployment-wide name is the list of
  // them, so only the channel's described provider can name either row correctly.
  const page = newPage();
  const rooms = [
    { id: "1110000000000000471", label: "discord room", writable: true, alias: null, added: false, provider: "discord" },
    { id: "C0471AAAAA", label: "slack room", writable: true, alias: null, added: false, provider: "work" },
  ];
  page.channels = rooms;
  page.providers = [serviceOf("discord", "Discord"), serviceOf("work", "Slack")];
  page.chatProviderName = "Discord and Slack";
  await signIn(page);
  await showDiscord(page, []);
  for (const [room, name, other] of [[rooms[0], "Discord", "Slack"], [rooms[1], "Slack", "Discord"]]) {
    page.el("discord-channel").value = room.id;
    await page.el("discord-channel").dispatch("change");
    await page.settle();
    page.replyResponse = gatewayLost;
    page.outcomeResponse = () => new Promise(() => {});
    page.el("channel-compose-text").setValue(`slow in ${room.label}`);
    const sent = page.el("channel-send").click();
    await page.settle();
    const words = outgoingRows(page)[0].text();
    assert.match(words, new RegExp(`${name} is slow to confirm…`), `${room.label}: ${words}`);
    assert.ok(!words.includes(other), `${room.label} named ${other}: ${words}`);
    page.expireTimers((OUTGOING_OUTCOME_WAIT_S + 10) * 1000);
    await sent;
    await page.settle();
  }
});

test("`#468 send-dedupe`: the stream's copy of a post made under a send's key settles it, unconfirmed, without posting", async () => {
  const page = await unkeyedChannel();
  const parts = threeParts(["landed after all"]).slice(0, 1);
  page.replyResponse = gatewayLost;
  await sendChannel(page, "landed after all");
  const row = outgoingRows(page)[0];
  assert.equal(row.getAttribute("data-send-state"), "unconfirmed", "the premise is a send nobody could vouch for");
  const key = posted(page)[0].idempotency_key;
  // Somebody else's key, or no key, settles nothing and asks nothing.
  await deliver(page, page.stream(), sseMessage(message({ id: "9448000000000000099", content: "other" }),
    { self_posted: true, client_key: "outgoing-not-this-page" }));
  await page.settle();
  assert.equal(page.outcomeAsks.length, 1, "a key this page does not hold was asked about");
  page.outcomeResponse = async () => json(200, { posted: parts[0], parts });
  await deliver(page, page.stream(), sseMessage(parts[0], { self_posted: true, client_key: key }));
  await settleSend(page);
  assert.equal(page.outcomeAsks.length, 2, "the echo did not ask what became of the send");
  assert.equal(page.outcomeAsks[1].body.idempotency_key, key);
  assert.equal(page.repliesPosted.length, 1, "settling it posted it again");
  assert.equal(outgoingRows(page).length, 0, `the send stayed: ${outgoingRows(page)[0]?.text()}`);
});

test("`#468 send-dedupe`: a send left unconfirmed by a closed page is asked about once when the page loads again", async () => {
  const page = await unkeyedChannel();
  page.replyResponse = gatewayLost;
  await sendChannel(page, "sent before the reload");
  const first = posted(page)[0];
  assert.equal(savedOutgoing(page)[0].state, "unconfirmed");
  const parts = threeParts(["sent before the reload"]).slice(0, 1);
  // The server has it: settled on load, and nothing posted.
  const found = reloadWith(new Map(page.storage), []);
  found.chatProviderName = "Other Chat";
  found.outcomeResponse = async () => json(200, { posted: parts[0], parts });
  await signIn(found);
  await settleSend(found);
  assert.equal(found.outcomeAsks.length, 1, "the reloaded page did not ask about its unconfirmed send");
  assert.deepEqual(found.outcomeAsks[0].body, first, "the ask did not name the post that was sent");
  assert.equal(found.repliesPosted.length, 0, "the reloaded page posted it");
  assert.equal(savedOutgoing(found)[0]?.state ?? "sent", "sent");
  // The server does not have it: left as it was, said as it was, for the reader.
  const unknown = reloadWith(new Map(page.storage), []);
  unknown.chatProviderName = "Other Chat";
  await signIn(unknown);
  await settleSend(unknown);
  assert.equal(unknown.outcomeAsks.length, 1);
  assert.equal(unknown.repliesPosted.length, 0);
  const saved = savedOutgoing(unknown)[0];
  assert.equal(saved.state, "unconfirmed");
  assert.ok(saved.detail, "the unconfirmed send lost what was said of it");
  assert.equal(saved.detail, savedOutgoing(page)[0].detail, "asking changed what is said of the send");
});

test("`#3469` fold: an unconfirmed send is asked about after a credential change, and a never-left answer still doesn't post it", async () => {
  const page = await unkeyedChannel();
  page.replyResponse = gatewayLost;
  await sendChannel(page, "sent under the first token");
  assert.equal(savedOutgoing(page)[0].state, "unconfirmed",
    "fixture: the send wasn't left unconfirmed");
  const asks = page.outcomeAsks.length;
  // The same server process now proves it never received the post. On the
  // load's settle that would free the attempt to post fresh, which is exactly
  // why a plain latch reset couldn't be the fix here.
  page.outcomeResponse = async () => json(404, {
    error: "post_unknown", detail: "no record of that post", boot_id: "boot-1", never_received: true,
  });
  const TOKEN_B = "write-token-bbbbbbbbbbbbbbbb";
  page.storage.set(TOKEN_STORAGE_KEY, TOKEN_B);
  const from = page.requests.length;
  await storageChanged(page);
  await recoverCredential(page);
  await settleSend(page);
  assert.equal(page.outcomeAsks.length, asks + 1,
    "the next proved token didn't ask about the unconfirmed send");
  assert.ok(requestsUnder(page, TOKEN_B, from).some((request) => request.includes("/reply/outcome")),
    "the ask didn't carry the replacement");
  assert.equal(page.repliesPosted.length, 1,
    "a never-left answer posted an old send fresh under the replacement");
  // The hold a confirmation or a remainder would take, not the ask's own
  // deadline: expiring 120000 fired a delay nothing had armed, so it proved
  // nothing about whether anything was waiting (`#3469` fold review).
  assert.equal(page.expireTimers(RETRY_FIRST_MS), 0,
    "the ask armed a hold for its own answer");
  await settleSend(page);
  assert.equal(page.repliesPosted.length, 1, "an automatic retry followed the ask");
  assert.deepEqual(wireFrom(page, from).filter((one) => /^POST .*\/reply(\?| \[)/.test(one)), [],
    "a post reached the wire under some credential, or none");
  assert.equal(page.outcomeAsks.length, asks + 1, "the ask held to ask again");
  assert.equal(savedOutgoing(page)[0].state, "unconfirmed",
    "the entry didn't stay the reader's");
  // Their Retry is their act, under the token standing when they press it.
  page.replyResponse = sentOk;
  page.outcomeResponse = null;
  const row = outgoingRows(page)[0];
  assert.ok(row, "fixture: no outgoing row stood to retry");
  await outgoingRetry(row).click();
  await settleSend(page);
  assert.equal(page.repliesPosted.length, 2, "the reader's Retry didn't post it");
  assert.ok(requestsUnder(page, TOKEN_B, from)
    .some((request) => /POST .*\/reply(\?|$)/.test(request)),
    "the Retry didn't go under the replacement");
});

// --- ask-only is the entry's, not one settle's (`#3469` fold) ----------------------------------
//
// Dispatch honoured the forget's settle, and that wasn't the whole boundary:
// its 207 left an unconfirmed send with no hold, which is exactly what a
// stream echo settles plainly, so the replayed echo asked again, armed the
// remainder and posted it under the replacement. Dismiss-then-Undo dropped
// the flag from the hold it restored. The forget marks the entry itself now,
// so every door meets the same entry. Each test below stages that 207, then
// the door, and reads the whole wire — a negative over one token's share
// can't see the old token or an empty bearer going out.

const TOKEN_B = "write-token-bbbbbbbbbbbbbbbb";
/** The outcome route's 207: part landed, a resumable remainder the page may retry on its own. */
const partlyPosted = async () => json(207, {
  error: "partially_posted", posted: 1, unsent: "the remainder", uncertain: true,
  retryable: true, resumable: true, detail: "part failed",
});
/** Every reply POST on the whole wire from `from`, whatever credential it carried. */
const replyPosts = (page, from = 0) =>
  wireFrom(page, from).filter((one) => /^POST .*\/reply(\?| \[)/.test(one));
/** Another tab saved the replacement; this page notices, forgets and proves it. */
async function replaceToken(page) {
  page.storage.set(TOKEN_STORAGE_KEY, TOKEN_B);
  const from = page.requests.length;
  await storageChanged(page);
  await recoverCredential(page);
  await settleSend(page);
  return from;
}

test("`#3469` fold: a stream echo after an ask-only 207 asks again and posts no remainder, and Retry then does", async () => {
  const page = await unkeyedChannel();
  page.replyResponse = gatewayLost;
  await sendChannel(page, "the whole of it");
  assert.equal(savedOutgoing(page)[0].state, "unconfirmed", "fixture: the send wasn't unconfirmed");
  const key = posted(page)[0].idempotency_key;
  const asks = page.outcomeAsks.length;
  page.outcomeResponse = partlyPosted;
  const from = await replaceToken(page);
  assert.equal(page.outcomeAsks.length, asks + 1, "fixture: the forget's settle didn't ask");
  assert.equal(savedOutgoing(page)[0].askOnly, true, "the forget didn't mark the entry itself");
  assert.equal(savedOutgoing(page)[0].remaining, "the remainder");
  assert.equal(page.expireTimers(RETRY_FIRST_MS), 0, "the ask-only 207 armed its own remainder");

  // The channel stream replays the part that landed, under this send's key.
  // Positive control first: the echo really reaches the settle, because it
  // asks the outcome route once more.
  await deliver(page, page.stream(), sseMessage(
    message({ id: "9448000000000000077", content: "the part that landed" }),
    { self_posted: true, client_key: key }));
  await settleSend(page);
  assert.equal(page.outcomeAsks.length, asks + 2, "the echo didn't ask, so this test proves nothing");
  assert.equal(page.expireTimers(RETRY_FIRST_MS), 0, "the echo armed the remainder to go on its own");
  await settleSend(page);
  assert.deepEqual(replyPosts(page, from), [], "the remainder posted under the replacement");
  assert.equal(savedOutgoing(page)[0].state, "unconfirmed", "the entry didn't stay the reader's");

  // Their Retry clears the mark and posts the remainder, under the
  // replacement. Without this the test above would also pass on a page
  // that had simply broken sending.
  page.replyResponse = sentOk;
  page.outcomeResponse = null;
  await outgoingRetry(outgoingRows(page)[0]).click();
  await settleSend(page);
  const posts = replyPosts(page, from);
  assert.equal(posts.length, 1, `the reader's Retry didn't post exactly once: ${posts}`);
  assert.ok(posts[0].includes(`Bearer ${TOKEN_B}`), `the Retry didn't go under the replacement: ${posts[0]}`);
  assert.equal(page.repliesPosted.at(-1).body.text, "the remainder");
});

test("`#3469` fold: Dismiss then Undo keeps a confirmation hold ask-only, so its 207 posts no remainder", async () => {
  const page = await unkeyedChannel();
  page.replyResponse = gatewayLost;
  await sendChannel(page, "dismissed while confirming");
  const asks = page.outcomeAsks.length;
  // The forget's ask can't reach the server, so the entry holds to ask again.
  // That hold is the only kind Undo can put back here, and it's the one whose
  // restored shape used to leave the flag behind.
  page.outcomeResponse = async () => { throw new TypeError("Failed to fetch"); };
  const from = await replaceToken(page);
  assert.equal(page.outcomeAsks.length, asks + 1, "fixture: the forget's settle didn't ask");
  assert.equal([...page.timers.values()].filter((timer) => timer.ms === RETRY_FIRST_MS).length, 1,
    "fixture: no confirmation hold was armed to dismiss");
  await outgoingDismiss(outgoingRows(page)[0]).click();
  await page.settle();
  assert.equal(outgoingRows(page).length, 0, "fixture: the send wasn't dismissed");
  await page.el("undo-send-dismiss").click();
  await page.settle();
  assert.equal(savedOutgoing(page)[0].askOnly, true,
    "the saved copy Undo read back had lost the entry's mark");
  // The hold really came back, and firing it gets the 207.
  page.outcomeResponse = partlyPosted;
  assert.equal(page.expireTimers(RETRY_FIRST_MS), 1, "Undo didn't put the confirmation hold back");
  await settleSend(page);
  assert.equal(page.outcomeAsks.length, asks + 2, "the restored hold didn't ask, so this test proves nothing");
  assert.equal(page.expireTimers(RETRY_FIRST_MS), 0, "the restored hold's 207 armed the remainder");
  await settleSend(page);
  assert.deepEqual(replyPosts(page, from), [], "Undo posted the remainder under the replacement");
  assert.equal(savedOutgoing(page)[0].state, "unconfirmed");
});

test("`#3469` fold: Edit takes an ask-only send back as a draft, and sending those words posts them", async () => {
  const page = await unkeyedChannel();
  page.replyResponse = errorResponse(403, "refused", "You cannot post to this channel.");
  await sendChannel(page, "refused under the first token");
  assert.equal(savedOutgoing(page)[0].state, "failed", "fixture: the send wasn't refused");
  const from = await replaceToken(page);
  assert.equal(savedOutgoing(page)[0].askOnly, true,
    "a failed send wasn't marked, so Edit below would clear nothing");
  assert.deepEqual(replyPosts(page, from), [], "the recovery sent the failed entry on its own");
  await outgoingEdit(outgoingRows(page)[0]).click();
  await page.settle();
  assert.equal(savedOutgoing(page).length, 0, "Edit left the marked entry in the outbox");
  assert.ok(page.el("channel-compose-text").value.includes("refused under the first token"),
    `Edit didn't put the words back: ${page.el("channel-compose-text").value}`);
  // A new send of the reader's, under the token standing now.
  page.replyResponse = sentOk;
  await page.el("channel-send").click();
  await settleSend(page);
  const posts = replyPosts(page, from);
  assert.equal(posts.length, 1, `sending the edited draft didn't post exactly once: ${posts}`);
  assert.ok(posts[0].includes(`Bearer ${TOKEN_B}`), `it didn't go under the replacement: ${posts[0]}`);
  assert.equal(page.repliesPosted.at(-1).body.text, "refused under the first token");
});

test("`#3469` fold: a reload keeps an ask-only entry ask-only, and an ordinary one still recovers its remainder", async () => {
  const page = await unkeyedChannel();
  page.replyResponse = gatewayLost;
  await sendChannel(page, "left behind by a closed page");
  assert.equal(savedOutgoing(page)[0].state, "unconfirmed");
  const ordinary = new Map(page.storage);

  // Nobody changed the credential: the load's settle gets the 207 and its
  // remainder goes on its own, exactly as it always did. This is the control
  // the persisted mark mustn't break.
  const again = reloadWith(ordinary, [], (p) => { p.chatProviderName = "Other Chat"; });
  again.outcomeResponse = partlyPosted;
  again.replyResponse = sentOk;
  await signIn(again);
  await settleSend(again);
  assert.equal(again.outcomeAsks.length, 1, "the reload didn't ask about the unconfirmed send");
  assert.deepEqual(replyPosts(again), [], "the remainder went before its wait");
  assert.equal(again.expireTimers(RETRY_FIRST_MS), 1, "no remainder was armed for an ordinary entry");
  await settleSend(again);
  assert.equal(replyPosts(again).length, 1, "the ordinary remainder never went");
  assert.equal(again.repliesPosted.at(-1).body.text, "the remainder");

  // The same entry after a credential change, reloaded with the replacement
  // already saved. The credential changed whether this page saw it or not,
  // so the load's settle asks and stops there.
  page.outcomeResponse = partlyPosted;
  await replaceToken(page);
  assert.equal(savedOutgoing(page)[0].askOnly, true, "fixture: the entry wasn't marked before the reload");
  const marked = reloadWith(new Map(page.storage), [], (p) => { p.chatProviderName = "Other Chat"; });
  marked.outcomeResponse = partlyPosted;
  marked.replyResponse = sentOk;
  // Save the token already standing, since `signIn` would save the first
  // one and make this another credential change rather than a reload.
  marked.el("api-token").value = TOKEN_B;
  await marked.el("save-token").click();
  await marked.settle();
  await settleSend(marked);
  assert.equal(marked.outcomeAsks.length, 1, "the reload didn't ask, so this half proves nothing");
  assert.equal(marked.expireTimers(RETRY_FIRST_MS), 0, "the load's settle armed a marked remainder");
  await settleSend(marked);
  assert.deepEqual(replyPosts(marked), [], "a reload posted a marked remainder");
  assert.equal(savedOutgoing(marked)[0].state, "unconfirmed");
});
