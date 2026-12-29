// The app page's tests: search: on screen, further back, in the threads' replies, and on the server.
//
// One feature's file of the suite tests/js/voice_page.test.mjs runs, against the fixture in
// ./fixture.mjs. Run with the rest of the suite, or alone: node --test tests/js/page/search.mjs.

import assert from "node:assert/strict";

import { cycleView, ALICE, CHANNEL, CODER, CSS, FakeElement, HOLD_MS, HTML, HTML_CODE, LINK_ATTRS, PAGE_CODE,
  RECORD_EPOCH, SCRIPT, UNPACK_STORAGE, allLeavingOut, assertMarkupContains, assistantSays,
  authorChannel, authorState, backlog, beforeOf, boxesOf, brokenModule, builtSince, cardRow, channelSummaryText,
  chooseAuthor, chooseReadMode, collapsedRows, doneButton, cssBlock, cssBlockIn, cssRules, deliver, enterVoice, excerptOf, foldButton,
  gate, headOf, hitsIn, inTwoColumns, json, lineText, longMessage, marksPending, message,
  messageCacheStatus, messageRows, newPage, nodeWithinFixture, openerOf, pagedThreads, passTime, pickThread,
  press, reReadChannel, reloadPage, repliesPage, replyHint, rowWithId, ruledRows, said,
  savedUiState, search, searchDay, searchHistory, searchMoment, showDiscord, showPinned, shownIds,
  signIn, sourceConstant, sseMessage, startTalking, startTalkingNamed, state, statusText, storedPin,
  tallChannel, tapArrow, tapRow, test, threadData, threadHistory, threadPage, threadsHistory, timelineAnswer,
  touchAt, turnTodoOn, twoColumns, typeAndPause, unfiltered, unpackPage, unpackRows, viewOf, youSay, togglePinned } from "./fixture.mjs";

/** Everything the record holds for one call, in the order it was said. */
function recorded(page, id, texts) {
  page.storedTurns.set(
    id,
    texts.map((text, i) => ({
      speaker: i % 2 === 0 ? "you" : "agent",
      text,
      at_ms: RECORD_EPOCH + i * 60_000,
    }))
  );
}

const TALKED_ABOUT = [
  "the mac runner stalled",
  "which runner do you mean",
  "the mac one, again",
  "a runner on the mac",
];

test("EVERY TERM HAS TO MATCH, WHICH IS WHAT MAKES A SECOND WORD WORTH TYPING", async () => {
  // AND, not OR. A reader types a second word to narrow, and a filter that widened on it would be
  // actively worse than no filter: the more they said about what they wanted, the more they would
  // get. Substring rather than whole-word, because "runner" has to find "runners".
  const page = newPage();
  recorded(page, "conv", TALKED_ABOUT);
  await signIn(page);
  await page.settle();
  assert.equal(unfiltered(page, "transcript").length, 4, "the record did not come back");

  await search(page, "runner");
  assert.deepStrictEqual(unfiltered(page, "transcript").map(said), [
    "the mac runner stalled",
    "which runner do you mean",
    "a runner on the mac",
  ]);

  await search(page, "runner mac");
  assert.deepStrictEqual(
    unfiltered(page, "transcript").map(said),
    ["the mac runner stalled", "a runner on the mac"],
    "a second term widened the search instead of narrowing it"
  );
});

test("A QUOTED PHRASE IS ONE TERM, AND HAS TO BE FOUND WHOLE", async () => {
  // The clause the owner spelled out — "allowing double quoting to group them into one string" —
  // and the fixture is built so that the two readings really do differ: `a runner on the mac`
  // contains both words and not the phrase, so a quoted search that still matched it would be a
  // search where the quotes changed nothing.
  const page = newPage();
  recorded(page, "conv", TALKED_ABOUT);
  await signIn(page);
  await page.settle();

  await search(page, `"mac runner"`);
  assert.deepStrictEqual(unfiltered(page, "transcript").map(said), ["the mac runner stalled"]);

  // ...and an UNTERMINATED quote groups to the end of what has been typed, rather than waiting for
  // its partner. This is the state the field is in for every keystroke between the two quotes, and
  // treating it as two loose words there makes the list flicker through a query nobody asked for.
  await search(page, `"mac runner`);
  assert.deepStrictEqual(
    unfiltered(page, "transcript").map(said),
    ["the mac runner stalled"],
    "a half-typed phrase was read as two separate words"
  );
});

test("`#3364 search-spaces`: an edge space asks for a word boundary, and the marks follow it", async () => {
  const page = newPage();
  await signIn(page);
  const rows = await showDiscord(page, [
    message({ id: "1", content: "the gate refused it" }),
    message({ id: "2", content: "refused first, then (fused) at last" }),
    message({ id: "3", content: "fusedness everywhere" }),
    message({ id: "4", content: "the coordinator wrote the handoff" }),
  ]);
  const standing = () => rows.filter((li) => !li.hasClass("search-hidden")).map((li) => li.getAttribute("data-id"));
  await typeAndPause(page, "fused");
  assert.deepStrictEqual(standing(), ["1", "2", "3"], "a plain term stopped matching substrings");
  // Adding the leading space has to re-judge and re-mark: the tree carries the
  // space, so neither the server key nor the mark key can reuse the old answer.
  await typeAndPause(page, " fused");
  assert.deepStrictEqual(standing(), ["2", "3"], "a leading space still let refused through");
  assert.deepStrictEqual(hitsIn(rows[1]), ["fused"], "the marks painted the refused the search rejected");
  await typeAndPause(page, " fused ");
  assert.deepStrictEqual(standing(), ["2"], "both edges together did not ask for the whole word");
  await typeAndPause(page, '" fused"');
  assert.deepStrictEqual(standing(), ["2", "3"], "a space just inside the quotes was trimmed away");
  // Internal spaces keep their meaning: two substrings, both required.
  await typeAndPause(page, "coord andoff");
  assert.deepStrictEqual(standing(), ["4"], "an internal space suddenly demanded a boundary");
});

test("THE COUNT NAMES ITS DENOMINATOR, BECAUSE THE SCREEN IS ONLY A SUFFIX OF THE RECORD", async () => {
  // The honesty clause, and `#128 transcript-history` is what made it necessary: the transcript on
  // screen is a bounded window onto a much longer record, so "no matches" and "never said" are
  // different answers. A bare "1" would let a reader conclude the second when the page only knows
  // the first.
  const page = newPage();
  recorded(page, "conv", TALKED_ABOUT);
  await signIn(page);
  await enterVoice(page);
  await page.settle();
  assert.equal(page.el("search-count").textContent, "", "a count stands with nothing to count");

  await search(page, "runner mac");
  assert.equal(page.el("search-count").textContent, "2 of 4 loaded");
  assert.equal(page.el("search-count").hidden, false, "the count is not on screen to be read");

  // An empty field is not a filter, and must not read as "0 of 4".
  await search(page, "   ");
  assert.equal(page.el("search-count").textContent, "");
  assert.equal(unfiltered(page, "transcript").length, 4, "whitespace hid the whole record");
});

test("a rule the PAGE drew goes away with the rows it was explaining", async () => {
  // A seam says "the agent below this never heard the words above it". Left standing over a
  // filtered list it says that about two rows that are no longer adjacent, which is a claim about
  // the record that is simply false. It declares nothing searchable, which is how the filter knows.
  const page = newPage();
  recorded(page, "older", ["the mac runner stalled"]);
  recorded(page, "newer", ["and again this morning"]);
  await signIn(page);
  await page.settle();
  assert.ok(ruledRows(page).length > 0, "the fixture drew no seam to hide");

  await search(page, "runner");
  assert.deepStrictEqual(unfiltered(page, "transcript").map(said), ["the mac runner stalled"]);
  assert.equal(
    ruledRows(page).filter((li) => !li.hasClass("search-hidden")).length,
    0,
    "a boundary between two calls is still drawn between rows that are not beside each other"
  );
});

test("ONE QUERY FILTERS BOTH LISTS, BECAUSE A READER SWITCHES VIEWS WITHOUT SWITCHING SEARCH", async () => {
  // "It should work both for raw discord messages and for a transcript of the voice agent
  // discussion" — and they are one switch apart. A filter that applied to whichever list happened
  // to be up when it was typed would come off the moment the reader looked at the other one.
  const page = newPage();
  recorded(page, "conv", TALKED_ABOUT);
  await signIn(page);
  await page.settle();
  await search(page, "runner");

  await showDiscord(page, [
    message({ id: "1", content: "the runner is back" }),
    message({ id: "2", content: "deploy finished" }),
  ]);
  assert.equal(
    unfiltered(page, "discord-log").length,
    1,
    "the channel arrived unfiltered under a search that was already on"
  );
  // ...and the count now speaks for the list the reader is actually looking at.
  assert.equal(page.el("search-count").textContent, "1 of 2 loaded");

  await cycleView(page);
  await page.settle();
  await cycleView(page);
  await page.settle();
  assert.equal(page.el("search-count").textContent, "3 of 4 loaded", "the count stayed behind");
});

test("A TURN ARRIVING DURING A SEARCH ARRIVES FILTERED", async () => {
  // The failure this closes is quiet and total: a row appended by a path that does not re-apply
  // the filter lands among the matches, and the reader — who is reading a filtered list — takes
  // it for one. It reads as a search that silently stopped working.
  const page = newPage();
  await signIn(page);
  await startTalking(page);
  assistantSays(page, "the mac runner stalled");
  await page.settle();

  await search(page, "runner");
  assistantSays(page, "the deploy finished");
  assistantSays(page, "the other runner is fine");
  await page.settle();

  assert.deepStrictEqual(unfiltered(page, "transcript").map(said), [
    "the mac runner stalled",
    "the other runner is fine",
  ]);
});

test("THE FILTER HIDES WITH A CLASS OF ITS OWN, NEVER WITH THE ATTRIBUTE", async () => {
  // Load-bearing, and not a style preference. `hidden` is where the page records the OTHER reasons
  // a row is off screen — to-do mode, archived, which channel view is up. A filter that borrowed
  // it would leave every row it hid looking like a row hidden for one of those reasons, and
  // clearing the search would then put back rows the reader had archived.
  const page = newPage();
  recorded(page, "conv", TALKED_ABOUT);
  await signIn(page);
  await page.settle();

  await search(page, "stalled");
  const missing = messageRows(page, "transcript").filter((row) => row.hasClass("search-hidden"));
  assert.equal(missing.length, 3, "nothing was filtered, so this proves nothing");
  for (const row of missing) {
    assert.equal(row.hidden, false, "the filter wrote the attribute that means something else");
  }
  // ...and the row keeps whatever else it was wearing, which is what says who said it.
  assert.ok(
    missing.every((row) => row.hasClass("mine") || row.hasClass("theirs")),
    "filtering a row forgot which side of the transcript it is on"
  );
});

test("CLOSING THE GLASS PUTS EVERY ROW BACK, BECAUSE A FILTER NOBODY CAN SEE IS THE WORST STATE", async () => {
  // A query parked behind a shut control is the one outcome worse than no search at all: the
  // messages are gone and nothing on the screen says why. Closing clears; it is not a second
  // switch. Escape does the same thing, because on a desktop that is the key a hand reaches for
  // and on a phone keyboard it is the only one there is.
  const page = newPage();
  recorded(page, "conv", TALKED_ABOUT);
  await signIn(page);
  await page.settle();

  await search(page, "stalled");
  assert.equal(unfiltered(page, "transcript").length, 1);
  assert.equal(page.el("search-toggle").getAttribute("aria-pressed"), "true");

  await page.el("search-toggle").click();
  assert.equal(unfiltered(page, "transcript").length, 4, "closing the glass left the filter on");
  assert.equal(page.el("search-field").value, "", "the query is parked behind a shut control");
  assert.equal(page.el("search-field").hidden, true);
  assert.equal(page.el("search-toggle").getAttribute("aria-pressed"), "false");

  await search(page, "stalled");
  assert.equal(unfiltered(page, "transcript").length, 1);
  await page.el("search-field").dispatch("keydown", { key: "Escape" });
  assert.equal(unfiltered(page, "transcript").length, 4, "Escape left the filter on");
  assert.equal(page.el("search-field").hidden, true, "Escape left the field open");
});

test("THE X ON THE RIGHT OF THE BAR CLOSES THE SEARCH AND PUTS EVERY ROW BACK", async () => {
  // `#1968 vibe-talk-search-close-x`. The magnifier's second tap was the only way out and
  // nothing said so; the X says it. It stands only while the bar is open, at its right-hand
  // end, named for a screen reader, and a press is the magnifier's close: query cleared,
  // every row back, the field folded away.
  const page = newPage();
  recorded(page, "conv", TALKED_ABOUT);
  await signIn(page);
  await page.settle();
  const close = page.el("search-close");
  assert.equal(close.hidden, true, "the X stands with the search closed");
  // The fixture takes only `hidden` and `aria-pressed` from the markup, so the name and
  // the button type are read from the served markup itself.
  assert.match(HTML, /<button id="search-close"[^>]*type="button"[^>]*aria-label="Close search"/,
    "the X has no accessible name in the markup");
  assertMarkupContains("search-float", "search-close");
  // The target is the bar's own 44px square, not the 36px disc drawn inside the toggles.
  assert.match(cssBlock("#search-close"), /width:\s*var\(--toggle-hit\)/);
  assert.match(cssBlock("#search-close"), /height:\s*var\(--toggle-hit\)/);
  assert.match(cssBlock("#search-close"), /margin-left:\s*auto/, "the X is not held to the right of the bar");

  await search(page, "stalled");
  assert.equal(unfiltered(page, "transcript").length, 1);
  assert.equal(close.hidden, false, "the X did not stand with the bar open");

  await close.click();
  assert.equal(unfiltered(page, "transcript").length, 4, "the X left the filter on");
  assert.equal(page.el("search-field").value, "", "the X parked the query behind a shut control");
  assert.equal(page.el("search-field").hidden, true, "the X left the field open");
  assert.equal(close.hidden, true, "the X stayed up over a closed search");
  assert.equal(page.el("search-toggle").getAttribute("aria-pressed"), "false");
});

test("NOTHING MATCHED IS SAID WHERE THE MESSAGES WERE, NOT ONLY IN THE CORNER", async () => {
  // The state this closes is a blank screen. Every row is still IN the list — hidden by a class,
  // which is the whole design — so neither pane's own empty state fires, and the only thing
  // reporting what happened would be "0 of 4 loaded" in 0.75rem grey type at the far end of the
  // search bar. A reader who does not find that concludes the page broke.
  const page = newPage();
  recorded(page, "conv", TALKED_ABOUT);
  await signIn(page);
  await enterVoice(page);
  await page.settle();
  assert.equal(page.el("search-empty").hidden, true, "it is standing with nothing to explain");

  await search(page, "kubernetes");
  assert.equal(unfiltered(page, "transcript").length, 0, "the fixture matched something after all");
  assert.equal(page.el("search-empty").hidden, false, "a blank list and no word about why");
  assert.equal(page.el("search-count").textContent, "0 of 4 loaded");

  // ...and it goes the moment there is anything to look at again, because a "nothing matched"
  // standing over matches is worse than no notice at all.
  await search(page, "runner");
  assert.equal(page.el("search-empty").hidden, true, "it stayed up over a list with rows in it");
});

test("a list that was empty BEFORE the search says why in its own words, not the filter's", async () => {
  // The notice claims the search emptied the list. Over a transcript that never had a turn in it
  // that is simply false, and it would also be covering the page's own invitation to start one.
  const page = newPage();
  await signIn(page);
  await page.settle();
  assert.equal(page.el("transcript").children.length, 0, "the fixture arrived with a record");

  await search(page, "kubernetes");
  assert.equal(page.el("search-empty").hidden, true, "the filter took the blame for an empty page");
  assert.equal(page.el("empty-state").hidden, false, "the invitation to start talking went away");
});

test("WITH THE BAR IN THE HEADER, SEARCHING LEAVES IT THERE, BECAUSE THE FIELD FLOATS OVER THE LIST", async () => {
  // REWRITTEN BY `#197 floating-search`. This used to be the one collision `#129 message-search`
  // had with `#58 control-bar`: the field opened in the header row, two elastic things in a 375px
  // header is a search field about a word wide, and so the bar yielded the row for the duration.
  // The field opens over the top of the LIST now, in both placements, so the collision is gone and
  // so is the yielding — a reader who put the bar up there keeps it while they search.
  const page = newPage();
  recorded(page, "conv", TALKED_ABOUT);
  await signIn(page);
  await page.settle();
  await page.el("open-settings").click();
  page.el("bar-placement").value = "top";
  await page.el("bar-placement").dispatch("change");
  await page.el("close-settings").click();
  assert.equal(page.el("control-bar").hidden, false, "the fixture never got the bar up there");
  assert.equal(page.el("topbar").hidden, false, "the bar is in a header that is not shown");

  await search(page, "runner");
  assert.equal(page.el("control-bar").hidden, false, "opening the search took the bar away");
  assert.equal(page.el("topbar").hidden, false, "opening the search took the header away");
  assert.equal(page.el("search-field").hidden, false, "the field did not open");
  assert.equal(unfiltered(page, "transcript").length, 3, "the search stopped filtering up here");

  await page.el("search-toggle").click();
  assert.equal(page.el("control-bar").hidden, false, "shutting the glass moved the bar");
  assert.equal(unfiltered(page, "transcript").length, 4);
});

test("THE GLASS GROWS INTO A BAR OVER THE LIST, THE PILL GIVES WAY, AND CLOSING FOLDS IT BACK", async () => {
  // `#197 floating-search`. The glass and the freshness pill share one line over the top of the
  // list, so the open bar — field, count and glass, along that line — would be drawn straight over
  // the pill if the pill stayed. It gives way, exactly as it gives way to a pull, and comes back
  // the moment the bar folds. `data-searching` on #screen-main is what web/voice.css keys the
  // bar's shape and the room at the head of the list off; asserted here because nothing else can
  // see whether the script ever sets it.
  const page = newPage();
  await signIn(page);
  await showDiscord(page, [
    message({ id: "1", content: "the mac runner stalled" }),
    message({ id: "2", content: "a different subject" }),
  ]);
  const pill = page.el("channel-freshness");
  const searching = () => page.el("screen-main").hasAttribute("data-searching");
  assert.equal(pill.hidden, false, "the fixture never put the pill on the line");
  assert.equal(searching(), false, "the bar ships open");
  assert.equal(page.el("topbar").hidden, true, "the header came back over the channel");

  await page.el("search-toggle").click();
  assert.equal(searching(), true, "the bar did not open over the list");
  assert.equal(page.el("search-field").hidden, false, "the field did not open");
  assert.equal(pill.hidden, true, "the open bar is drawn over the pill");
  assert.equal(page.el("topbar").hidden, true, "opening the search spent a header row after all");
  // No room is reserved for the pill while it steps aside, or at any other time (`#1320`): the
  // bar makes its own room while open, and closed there is no band for the pill to return to.
  assert.equal(page.el("pane-discord").hasAttribute("data-freshness"), false);

  await page.el("search-field").setValue("stalled");
  assert.equal(unfiltered(page, "discord-log").length, 1, "the floating field does not filter");
  assert.equal(page.el("search-count").hidden, false, "the count is not on the bar");
  assert.equal(page.el("search-count").textContent, "1 of 2 loaded");

  await page.el("search-toggle").click();
  assert.equal(searching(), false, "closing left the bar's room at the head of the list");
  assert.equal(pill.hidden, false, "the pill did not come back when the bar folded");
  assert.equal(page.el("search-field").hidden, true);
  assert.equal(unfiltered(page, "discord-log").length, 2, "folding the bar left the filter on");

  // Escape folds it the same way.
  await search(page, "stalled");
  assert.equal(pill.hidden, true);
  await page.el("search-field").dispatch("keydown", { key: "Escape" });
  assert.equal(searching(), false, "Escape left the bar open");
  assert.equal(pill.hidden, false, "Escape left the pill hidden");
});

test("with search closed the list head reserves no band, with or without freshness showing", async () => {
  // `#1320 no-freshness-band`. The owner: the freshness chip "is designed as a floating chip
  // anyway", yet since `#1210` made `data-freshness` static the list kept a permanent header
  // band for it. Now no band is reserved while search is closed: the pill floats over the list
  // on its zero-height anchor, the first message sits at the top of the scroll area, and
  // showing, clearing or rewording the pill still moves nothing because it takes no layout room.
  const page = newPage();
  await signIn(page);
  await showDiscord(page, [
    message({ id: "1", content: "the first message at the head" }),
    message({ id: "2", content: "a different subject" }),
  ]);
  assert.equal(page.el("screen-main").hasAttribute("data-searching"), false, "search ships open");
  assert.equal(page.el("channel-freshness").hidden, false, "freshness is not showing");
  // No rule moves the scroll area down for the pill, and no static reservation marks the pane.
  assert.equal(
    cssRules(CSS, "#screen-main:not([data-searching]) > #scroll-area:has(> #pane-discord[data-freshness]:not([hidden]))").length,
    0,
    "the list head still reserves a band for the freshness pill while search is closed"
  );
  for (const block of cssRules(CSS, "#scroll-area")) {
    assert.doesNotMatch(block, /margin-top\s*:/, "the scroll area is pushed down from the top of its cell");
  }
  assert.equal(page.el("pane-discord").hasAttribute("data-freshness"), false,
    "the pane still carries the static freshness reservation");
  // The pill's line itself takes no room, so the first row is at the scroll area's head whether
  // the pill is showing or cleared.
  assert.match(cssBlock("#channel-freshness-anchor"), /height:\s*0/);
  const firstRow = () => page.el("discord-log").children[0];
  const headTop = () => firstRow().getBoundingClientRect().top;
  const withPill = headTop();
  page.el("channel-freshness").hidden = true;
  assert.equal(headTop(), withPill, "clearing the freshness pill moved the first message");
});

test("the open bar makes room for itself at the head of the list, the only room the head ever makes", () => {
  // The bar floats, so without room reserved under it the first match — the one a filter leaves
  // at the very top — would be underneath it. The room is padding inside the scroller, made only
  // while the bar is open: since `#1320 no-freshness-band` the closed state reserves no band for
  // the pill at all, so this replaces nothing and stacks under nothing.
  assert.match(
    cssBlock("#screen-main[data-searching] #scroll-area"),
    /padding-top:\s*calc\(var\(--float-line\) \+ var\(--search-bar\) \/ 2 \+ var\(--search-bar-extra\) \+ 0\.35rem \+ var\(--bucket-head\)\)/,
    "the list does not make room for the open bar"
  );
  assert.equal(cssRules(CSS, "#screen-main:not([data-searching]) > #scroll-area:has(> #pane-discord[data-freshness]:not([hidden]))").length, 0, "the pill's old band rule is still reserving room");
  assert.equal(cssRules(CSS, "#pane-discord[data-freshness]").length, 0,
    "the pill's room is padding inside the scroller again, which scrolls away");
  // ...and the bar is a panel of its own, so the count is not printed onto a message underneath.
  const open = cssBlock("#screen-main[data-searching] #search-float");
  assert.match(open, /background:\s*var\(--panel\)/);
  assert.match(open, /height:\s*var\(--search-bar\)/);
  assert.match(open, /left:\s*calc\(var\(--float-edge\) \+ env\(safe-area-inset-left\)\)/);
});

test("every list of messages is a list the filter reaches", () => {
  // The completeness rule, and the reason it is a test rather than a comment: the lists are
  // declared in the markup and the filter's set of them is declared in the script, so a fifth one
  // added to the page is unsearchable until somebody remembers this file. A reader who searches
  // and sees a list unchanged concludes the feature is broken, which — for that list — it is.
  const declared = /const SEARCH_LISTS = \[([^\]]*)\]/.exec(PAGE_CODE);
  assert.ok(declared, "the page's code no longer declares SEARCH_LISTS");
  const filtered = [...declared[1].matchAll(/"([^"]+)"/g)].map((m) => m[1]);
  // `#channel-summary` is built in the same idiom and holds no messages: it is the one-row seam
  // naming the channel, which `#63 status-line-placement` moved to the head of its own list so it
  // would scroll with what it describes. There is nothing in it for a query to match, and hiding
  // the channel's own name because it does not contain the search terms would read as a bug.
  //
  // It is EXCLUDED BY NAME rather than by a rule about what it contains, so that a fifth list
  // added to the page still fails here until somebody says which of the two kinds it is.
  const NOT_MESSAGES = ["channel-summary"];
  // `#229 desktop-two-column`. The right column's lists stand in for the channel pane's, by
  // `COLUMN_IDS`, and the filter reaches them the way everything else does: it runs once in each
  // column, and `el()` gives it that column's list for each id. So each counts as its counterpart.
  const table = /const COLUMN_IDS = \{([\s\S]*?)\n\};/.exec(PAGE_CODE);
  assert.ok(table, "the page's code no longer declares COLUMN_IDS");
  const standsFor = new Map([...table[1].matchAll(/"([^"]+)": "([^"]+)"/g)].map((m) => [m[2], m[1]]));
  const inMarkup = [...new Set([...HTML.matchAll(/<ol id="([^"]+)" class="messages"/g)]
    .map((m) => standsFor.get(m[1]) || m[1]))]
    .filter((id) => !NOT_MESSAGES.includes(id));
  assert.ok(inMarkup.length >= 4, "the markup scan stopped finding the lists it is about");
  assert.deepStrictEqual(
    [...filtered].sort(),
    [...inMarkup].sort(),
    "a list of messages on the page is one the search cannot touch"
  );
});

test("a vendor id that would have to be mangled to be legal becomes a LOCAL id instead", async () => {
  // Stripping illegal bytes makes two different vendor ids collapse onto one stored conversation
  // — `a/b` and `ab` are the same key once the slash is gone — and the two calls then interleave
  // in one transcript with nothing saying so.
  const page = newPage();
  await startTalkingNamed(page, "call/one");
  youSay(page, "first call");
  await page.settle();

  const second = newPage();
  await startTalkingNamed(second, "callone");
  youSay(second, "second call");
  await second.settle();

  const idOf = (p) =>
    /conversations\/([^/]+)\/turns/.exec(p.storeCalls.find((c) => c.startsWith("POST")))[1];
  assert.match(idOf(page), /^local-/, "a mangled vendor id was used as the key anyway");
  assert.notEqual(
    idOf(page),
    idOf(second),
    "two different calls were recorded into one stored conversation"
  );
  // The control: an id the server already accepts is passed through untouched, or every
  // conversation would be unmatchable against the vendor's own record of the same call.
  const clean = newPage();
  await startTalkingNamed(clean, "conv_from_vendor");
  youSay(clean, "hello");
  await clean.settle();
  assert.equal(idOf(clean), "conv_from_vendor");
});

test("CLEAR EMPTIES THE SCREEN AND ERASES NOTHING; FORGET ERASES AND LEAVES THE SCREEN", async () => {
  // The two records must not be able to disagree about what erases what. This is the assertion
  // that catches Clear quietly becoming a delete, and Forget quietly wiping the screen.
  const page = newPage();
  await startTalkingNamed(page);
  youSay(page, "what happened overnight");
  await page.settle();
  assert.equal(page.storedTurns.size, 1, "nothing was stored, so this test proves nothing");

  await page.el("clear-view").click(); // arms
  await page.el("clear-view").click(); // clears
  await page.settle();
  assert.equal(
    page.storedTurns.size,
    1,
    "Clear erased the durable record, which the settings screen promises it does not"
  );
  assert.equal(
    page.storeCalls.filter((c) => c.startsWith("DELETE")).length,
    0,
    `Clear issued a DELETE: ${page.storeCalls.join(", ")}`
  );

  // The control: the other button really does erase, so the assertion above is about Clear and
  // not about a page that cannot delete at all.
  const before = page.el("transcript").children.length;
  await page.el("forget-conversations").click();
  await page.settle();
  assert.equal(page.storedTurns.size, 0, "Forget stored conversations erased nothing");
  assert.equal(
    page.el("transcript").children.length,
    before,
    "Forget emptied the screen, which is Clear's job and not this one's"
  );
  assert.match(page.el("storage-state").textContent, /Erased 1 stored conversation\b/);
});

test("A STORE THAT IS DOWN NEVER INTERRUPTS THE CALL", async () => {
  // The owner is driving. A dead store must cost the record, not the conversation — and it must
  // say so once, in Settings, rather than raising a panel on every turn.
  const page = newPage();
  await startTalkingNamed(page);
  page.storeStatus = 503;

  youSay(page, "first");
  await page.settle();
  assistantSays(page, "second");
  youSay(page, "third");
  await page.settle();

  assert.equal(state(page), "live", "a failing store hung up the call");
  assert.equal(page.el("error").hidden, true, `the store raised an error panel: ${page.el("error").textContent}`);
  // `#1303 voice-transcript-share`: retrying is the point — one failure must not lose the
  // rest of the call — but it is bounded per turn, never a request per frame for ever.
  const posts = page.storeCalls.filter((c) => c.startsWith("POST")).length;
  assert.ok(posts > 1, `a transient failure was never retried: ${page.storeCalls.join(", ")}`);
  assert.ok(posts <= 20, `the page retried a broken store without bound: ${page.storeCalls.join(", ")}`);
  assert.match(
    page.el("storage-state").textContent,
    /Not recording/,
    "a store that gave up has to say so where it can be read afterwards"
  );
  assert.equal(
    page.el("transcript").children.filter((li) => li.className !== "seam").length,
    3,
    "the lines must still reach the screen when only the recording failed"
  );
});

test("a conversation id from the vendor is sanitised before it becomes a path", async () => {
  // The id is vendor-controlled text that is about to be interpolated into a URL. The server
  // refuses a bad one, but the page must not be the thing that sends it.
  const page = newPage();
  await startTalkingNamed(page, "../../etc/passwd");
  youSay(page, "hello");
  await page.settle();

  const posted = page.storeCalls.filter((c) => c.startsWith("POST"));
  assert.equal(posted.length, 1, `nothing was recorded: ${page.storeCalls.join(", ")}`);
  assert.ok(
    !posted[0].includes(".."),
    `the page put a traversal in the URL it requested: ${posted[0]}`
  );
  assert.match(posted[0], /^POST \/api\/v1\/conversations\/[A-Za-z0-9_-]+\/turns$/);
});

test("the settings screen states which control erases the record and which does not", () => {
  // Two controls, two different things erased. The page has to say which is which in the place
  // the button is, or the owner learns it by losing something.
  const note = HTML.slice(HTML.indexOf('id="continuity-note"'));
  assert.match(note, /leaves the stored record on the server untouched/);
  assert.match(note, /Forget stored conversations/);
  const settings = HTML.slice(HTML.indexOf('data-single-setting="storage"'));
  assert.match(settings, /not encrypted/, "an unencrypted record has to say so where it is offered");
  assert.match(settings, /id="forget-conversations"/);
});

// --- the hits, drawn where they are (#249 search-highlight) ----------------------------------------
//
// The owner: "if I search for the word "engine" let's say, it's still weird that we don't highlight
// where the word hits within the filtered messages that have the word." Each hit is a `<mark>` built
// from text nodes, never from markup; the row says exactly what it said; and a folded message whose
// hit is beyond its fold says where under it.

/** A node as markup, its own text and its text nodes included, so a test can say exactly what is drawn. */
function drawnMarkup(node) {
  if (node.nodeType === 3) return node.textContent;
  const tag = String(node.tagName).toLowerCase();
  const cls = node.className ? ` class="${node.className}"` : "";
  return `<${tag}${cls}>${node.textContent}${node.children.map(drawnMarkup).join("")}</${tag}>`;
}

/** What a row says, the lines drawn between rows (`#249`, `#250`) left out. */
const rowWords = (li) => li.children.filter((kid) => !kid.hasClass("row-seam")).map((kid) => kid.text()).join("");

test("`#249 search-highlight`: every hit of every term is marked where it is, whatever its case, and the row says what it said", async () => {
  const page = newPage();
  await signIn(page);
  const rows = await showDiscord(page, [
    message({ id: "1", content: "The Engine stalled; restart the ENGINE and the engine room." }),
    message({ id: "2", content: "nothing about it here" }),
    // A word half in bold is one word on screen, and one hit.
    message({ id: "3", content: "**en**gine notes", content_html: "<p><strong>en</strong>gine notes</p>\n" }),
  ]);
  const before = rows.map(rowWords);
  await typeAndPause(page, "engine");
  assert.deepStrictEqual(hitsIn(rows[0]), ["Engine", "ENGINE", "engine"], "a hit is unmarked, or marked in the wrong case");
  assert.deepStrictEqual(hitsIn(rows[1]), [], "a row the search hides was marked");
  assert.equal(drawnMarkup(boxesOf(rows[2])[0]),
    '<div class="md"><p><strong><mark class="search-hit">en</mark></strong><mark class="search-hit">gine</mark> notes</p>\n</div>',
    `a word half in bold is not marked whole, in its two pieces: ${drawnMarkup(boxesOf(rows[2])[0])}`);
  assert.deepStrictEqual(rows.map(rowWords), before, "marking the hits changed what a row says");
  // Two terms, and a quoted phrase: each term's hits; a phrase's only where it is whole.
  await typeAndPause(page, "restart engine");
  assert.deepStrictEqual(hitsIn(rows[0]), ["Engine", "restart", "ENGINE", "engine"]);
  await typeAndPause(page, "\"engine room\"");
  assert.deepStrictEqual(hitsIn(rows[0]), ["engine room"], "a phrase was marked word by word");
  // Overlapping hits of two terms are one mark.
  await typeAndPause(page, "engi gine");
  assert.deepStrictEqual(hitsIn(rows[0]), ["Engine", "ENGINE", "engine"], "overlapping hits were marked twice");
  // Cleared, every mark goes and the text is whole again, a text node as it was.
  await page.el("search-field").setValue("");
  assert.deepStrictEqual(rows.flatMap(hitsIn), [], "a mark outlived the search");
  assert.equal(drawnMarkup(boxesOf(rows[2])[0]), '<div class="md"><p><strong>en</strong>gine notes</p>\n</div>');
  assert.deepStrictEqual(rows.map(rowWords), before);
  await typeAndPause(page, "engine");
  await page.el("search-toggle").click();
  await page.settle();
  assert.deepStrictEqual(rows.flatMap(hitsIn), [], "closing the search left its marks");
});

test("`#249 search-highlight`: hits in code, in a link's words, a link's address alone, the author and a rich header's pieces are all shown", async () => {
  const page = newPage();
  await signIn(page);
  const rows = await showDiscord(page, [
    message({ id: "1", content: "run `engine --check` first",
      content_html: "<p>run <code>engine --check</code> first</p>\n" }),
    message({ id: "2", content: "see [the engine docs](https://example.com/manual) and [this](https://example.com/engine)",
      content_html: `<p>see <a href="https://example.com/manual" ${LINK_ATTRS}>the engine docs</a> and ` +
        `<a href="https://example.com/engine" ${LINK_ATTRS}>this</a></p>\n` }),
    message({ id: "3", content: "an engine report", ...ALICE, author: "engineer" }),
    message({ id: "4", content: "[engine-bot] Engine check, 9:05 AM ET. All green.",
      heading: { tag: "engine-bot", time: "9:05 AM ET", title: "Engine check", cut: 39 } }),
  ]);
  await typeAndPause(page, "engine");
  assert.deepStrictEqual(hitsIn(rows[0]), ["engine"], "a hit in code is not marked");
  assert.deepStrictEqual(hitsIn(rows[1]), ["engine"], "a hit in a link's words is not marked");
  const anchors = rows[1].descendants().filter((node) => node.tagName === "a");
  assert.deepStrictEqual(anchors.map((a) => a.hasClass("search-hit-link")), [false, true],
    "only the link whose address alone holds the word is outlined");
  const author = rows[2].descendants().find((node) => node.hasClass("msg-author"));
  assert.equal(author.getAttribute("data-search-hit"), "", "an author whose name holds the word is not lit");
  assert.equal(author.text(), "engineer", "lighting the author changed its name");
  // The header's pieces, each on its own; and the words they restate, hidden while the header shows.
  const head = headOf(rows[3]);
  assert.deepStrictEqual(head.children.map((piece) => [piece.className, piece.text(), hitsIn({ children: [piece] }).length]),
    [["rh-tag", "engine-bot", 1], ["rh-title", "Engine check", 1], ["rh-time", "@9:05 AM ET", 0]]);
  // Links alone keeps the whole message that holds a hyperlink, its marks and outline as they
  // stood, and opens the menu with the kinds (and link text) waiting on URLs only.
  await page.el("links-filter").click();
  await page.settle();
  assert.deepStrictEqual(rows.filter((li) => !li.hasClass("search-hidden")).map((li) => li.getAttribute("data-id")), ["2"],
    "Links did not keep just the message holding a hyperlink");
  assert.equal(rows[1].children.some((node) => node.className === "row-links"), false,
    "Links alone stripped the message to a link list");
  assert.ok(rowWords(rows[1]).includes("see the engine docs and this"), "Links alone did not show the whole message");
  assert.deepStrictEqual(hitsIn(rows[1]), ["engine"], "Links alone lost the hit in a link's words");
  assert.deepStrictEqual(anchors.map((a) => a.hasClass("search-hit-link")), [false, true],
    "Links alone lost the outline of the link found by its address");
  assert.deepStrictEqual(
    [page.el("link-kinds").hidden, page.el("links-urls-only").checked,
      page.el("links-include-text").disabled, page.el("link-kind-chips").hidden],
    [false, false, true, true], "Links did not open its menu with the kinds waiting on URLs only");
  // URLs only draws the addresses in place of the text: the address holding the word now says
  // it, so it is marked there rather than outlined for a word nowhere on screen.
  await page.el("links-urls-only").setChecked(true);
  await page.settle();
  assert.deepStrictEqual([page.el("links-include-text").disabled, page.el("link-kind-chips").hidden], [false, false],
    "URLs only did not free link text and stand the kinds");
  const list = rows[1].children.find((node) => node.className === "row-links");
  assert.ok(list, "URLs only drew no link list");
  assert.deepStrictEqual(list.children.map((node) => node.text()),
    ["https://example.com/manual", "https://example.com/engine"], "URLs only listed more than the addresses");
  assert.deepStrictEqual(list.descendants().filter((node) => node.tagName === "mark").map((node) => node.text()), ["engine"],
    "a hit in the URLs-only list is not marked");
  assert.deepStrictEqual(list.children.map((node) => node.hasClass("search-hit-link")), [false, false],
    "an address drawn whole was outlined as though its word were nowhere on screen");
  // Including link text draws each name beside its address, and both hits are marked.
  await page.el("links-include-text").setChecked(true);
  await page.settle();
  const named = rows[1].children.find((node) => node.className === "row-links");
  assert.deepStrictEqual(named.children.map((node) => node.text()),
    ["the engine docs — https://example.com/manual", "this — https://example.com/engine"],
    "Include link text did not draw the names beside the addresses");
  assert.deepStrictEqual(named.descendants().filter((node) => node.tagName === "mark").map((node) => node.text()),
    ["engine", "engine"], "a hit in a name or an address is not marked once link text is included");
  await page.el("search-toggle").click();
  await page.settle();
  assert.equal(author.getAttribute("data-search-hit"), null, "the author stayed lit after the search");
  assert.deepStrictEqual(anchors.map((a) => a.hasClass("search-hit-link")), [false, false]);
});

test("`#1895 vibe-talk-link-search-semantics`: Links keeps whole messages holding a hyperlink, and URLs only reads addresses, then names when included", async () => {
  const page = newPage();
  await signIn(page);
  // The owner's shape: a Slack `<url|label>` nested in a markdown `[label](url)`, its address and
  // label both holding the word inside a longer word; a link whose label word the drawn text
  // shortens away; and a message with no link at all.
  const rows = await showDiscord(page, [
    message({ id: "1", content: "Thanks. Give it a minute, then reload: " +
      "[<http://interncache-all.example.test/manifold/|interncache-all.example.test/manifold/>…/ipfsmf-test-site-loader.html#…]" +
      "(<https://interncache-all.example.test/manifold/flat/ipfsmf-test-site-loader.html#bafy>)" }),
    message({ id: "2", content: "Read [the quarterly plan](https://example.test/x) before Friday",
      content_html: `<p>Read <a href="https://example.test/x" ${LINK_ATTRS}>the…plan</a> before Friday</p>\n` }),
    message({ id: "3", content: "no links in this one" }),
  ]);
  const shown = () => rows.filter((li) => !li.hasClass("search-hidden")).map((li) => li.getAttribute("data-id"));
  const listOf = (li) => li.children.find((node) => node.className === "row-links");
  const ask = async (query) => { await page.el("search-field").setValue(query); await page.settle(); };
  await search(page, "");
  await page.el("links-filter").click();
  await page.settle();
  // The click itself: whole messages with any hyperlink, the menu open over them, no list drawn
  // and the kinds not standing yet.
  assert.deepStrictEqual(shown(), ["1", "2"], "Links with no query did not keep just the messages holding a hyperlink");
  assert.deepStrictEqual(rows.map((li) => Boolean(listOf(li))), [false, false, false],
    "Links alone stripped a message to a link list");
  assert.ok(rowWords(rows[0]).includes("Thanks. Give it a minute, then reload:"), "Links alone did not show the whole message");
  assert.ok(rowWords(rows[1]).includes("before Friday"), "Links alone did not show the words around a link");
  assert.deepStrictEqual(
    [page.el("link-kinds").hidden, page.el("links-urls-only").checked,
      page.el("links-include-text").disabled, page.el("link-kind-chips").hidden],
    [false, false, true, true], "Links did not open its menu with the kinds waiting on URLs only");
  // The query still reads the whole message the hyperlink is in: its address, a word held only
  // in a link's name, and plain words around the link alike.
  await ask("INTERN");
  assert.deepStrictEqual(shown(), ["1"], "Links did not find the word inside the nested link's address");
  await ask("quarterly");
  assert.deepStrictEqual(shown(), ["2"], "Links did not find a word held only in a link's name");
  await ask("Friday");
  assert.deepStrictEqual(shown(), ["2"], "Links did not find a plain word of a message holding a hyperlink");
  await ask("links in this");
  assert.deepStrictEqual(shown(), [], "a message with no hyperlink matched under Links");
  // URLs only: word and phrase leaves read the addresses alone, the list stands in place of the
  // text, and an operator composes with the address rather than a link term rescuing the row.
  await ask("Friday");
  await page.el("links-urls-only").setChecked(true);
  await page.settle();
  assert.deepStrictEqual(shown(), [], "URLs only still read the words around a link");
  assert.deepStrictEqual([page.el("links-include-text").disabled, page.el("link-kind-chips").hidden], [false, false],
    "URLs only did not free link text and stand the kinds");
  await ask("INTERN");
  assert.deepStrictEqual(shown(), ["1"], "URLs only did not find the word inside the nested link's address");
  assert.ok(listOf(rows[0]), "the URLs-only row drew no link list");
  assert.ok(listOf(rows[0]).children.every((node) => node.text() === node.getAttribute("href")),
    "URLs only listed more than the addresses");
  assert.ok(listOf(rows[0]).text().includes("interncache-all.example.test"), "the URLs-only list left the address out");
  await ask("intern -interncache");
  assert.deepStrictEqual(shown(), [], "a negated word was bypassed by a link-term rescue");
  await ask("quarterly");
  assert.deepStrictEqual(shown(), [], "URLs only read a word held only in a link's name");
  await ask("\"quarterly plan\"");
  assert.deepStrictEqual(shown(), [], "URLs only read a phrase held only in a link's name");
  // Including link text reads the names beside the addresses — still not the words around them.
  await page.el("links-include-text").setChecked(true);
  await page.settle();
  assert.deepStrictEqual(shown(), ["2"], "Include link text did not find the phrase in a link's name");
  assert.ok(listOf(rows[1]), "the row found by its link's name drew no link list");
  assert.ok(listOf(rows[1]).text().includes("https://example.test/x"), "the list with link text left the address out");
  await ask("Friday");
  assert.deepStrictEqual(shown(), [], "Include link text read the words around a link");
  await ask("quarterly");
  assert.deepStrictEqual(shown(), ["2"], "Include link text did not find a word held only in a link's name");
  await page.el("links-filter").click();
  await page.settle();
  assert.deepStrictEqual(shown(), ["2"], "with Links off the name's word is no longer found");
  await page.el("search-field").setValue("nomatchword");
  await page.settle();
  assert.deepStrictEqual(shown(), [], "a word in no link or message matched");
});

test("`#1895 vibe-talk-link-search-semantics`: cards are chosen by their threads' links, with a query and with none", async () => {
  const page = newPage();
  const data = threadData();
  data.messages[4] = message({ id: "204", content: "second thread answer, see https://interncache-all.example.test/x",
    thread: data.messages[4].thread });
  page.threadingSupported = true;
  page.threads = data.threads;
  await signIn(page);
  await showDiscord(page, data.messages);
  await twoColumns(page);
  const cards = () => page.el("side-cards").children.filter((li) => li.hasAttribute("data-card"));
  const shownCards = () => cards().filter((li) => !li.hidden && !li.hasClass("search-hidden"))
    .map((li) => li.getAttribute("data-id"));
  await search(page, "");
  await page.el("links-filter").click();
  await page.settle();
  assert.deepStrictEqual(shownCards(), ["spaces/A/threads/another"],
    "Links with no query did not narrow the cards to the thread holding a link");
  assert.equal(page.el("link-kinds").hidden, false, "Links did not open its menu over the cards");
  await page.el("search-field").setValue("intern");
  await page.settle();
  assert.deepStrictEqual(shownCards(), ["spaces/A/threads/another"],
    "Links did not find the card whose reply's link holds the word");
  // By default the query reads the whole message the hyperlink is in, reply and all: "answer"
  // is in both replies, but only one reply holds a hyperlink.
  await page.el("search-field").setValue("answer");
  await page.settle();
  assert.deepStrictEqual(shownCards(), ["spaces/A/threads/another"],
    "Links did not find the card by a plain word of the reply holding the hyperlink, alone");
  // URLs only scopes the cards the same way: the plain word goes, the address stays, and a
  // negated word is not rescued by the link term.
  await page.el("links-urls-only").setChecked(true);
  await page.settle();
  assert.deepStrictEqual(shownCards(), [], "URLs only still chose a card by the words around a link");
  await page.el("search-field").setValue("intern");
  await page.settle();
  assert.deepStrictEqual(shownCards(), ["spaces/A/threads/another"],
    "URLs only did not find the card whose reply's address holds the word");
  await page.el("search-field").setValue("intern -interncache");
  await page.settle();
  assert.deepStrictEqual(shownCards(), [], "a negated word was bypassed by a link-term rescue over the cards");
  await page.el("search-field").setValue("quarterly");
  await page.settle();
  assert.deepStrictEqual(shownCards(), [], "a word in no thread's link left a card standing");
  assert.equal(page.el("side-list-state").textContent, "No threads with a link match that search.");
});

test("`#249 search-highlight`: markup in a message stays text, and a mark is built of text nodes, never parsed", async () => {
  const page = newPage();
  await signIn(page);
  const rows = await showDiscord(page, [
    message({ id: "1", content: "<b>engine</b> & <script>engine()</script>" }),
  ]);
  const templates = page.templatesParsed;
  await typeAndPause(page, "engine");
  assert.deepStrictEqual(hitsIn(rows[0]), ["engine", "engine"]);
  assert.equal(rows[0].text().includes("<b>engine</b> & <script>engine()</script>"), true, "the text is not what was written");
  for (const tag of ["b", "script"]) assert.ok(!page.createdTags.includes(tag), `the text became a <${tag}>`);
  assert.equal(page.templatesParsed, templates, "marking parsed something as HTML");
  // The page has two HTML sinks (a message's content_html, and the Documents reader's
  // sanitizer output), and marking added none.
  assert.equal((PAGE_CODE.match(/\.innerHTML\s*=/g) || []).length, 2, "a third place parses HTML");
});

test("`#249 search-highlight`: a combined row is marked in each of its messages, and a turn of the call is marked too", async () => {
  const page = newPage();
  await signIn(page);
  const first = message({ id: "1", content: "the engine part one" });
  const second = message({ id: "2", content: "and the engine part two",
    timestamp: new Date(Date.parse(first.timestamp) + 1500).toISOString() });
  const rows = await showDiscord(page, [first, second]);
  assert.equal(rows.length, 1, "the fixture made no combined row");
  await typeAndPause(page, "engine");
  assert.deepStrictEqual(boxesOf(rows[0]).map((box) => box.descendants().filter((n) => n.tagName === "mark").length), [1, 1]);
  // The call's transcript.
  await page.el("search-toggle").click();
  await startTalking(page);
  assistantSays(page, "the engine is warm");
  await page.settle();
  await typeAndPause(page, "warm");
  const turn = unfiltered(page, "transcript").find((li) => li.text().includes("engine is warm"));
  assert.deepStrictEqual(hitsIn(turn), ["warm"], "a turn of the call was not marked");
  assert.equal(said(turn), "the engine is warm");
});

test("`#249 search-highlight`: a folded message whose hit is past its fold says where, under it, until it is opened", async () => {
  const page = newPage();
  await signIn(page);
  const late = `${"plain words without it. ".repeat(14)}Then the engine stalled at noon, and later the engine ` +
    `restarted. ${"more plain words here. ".repeat(4)}`;
  const early = `The engine first. ${"plain words without it. ".repeat(14)}`;
  const many = Array.from({ length: 5 }, (_unused, i) => `${"filler words go on here. ".repeat(4)}engine ${i}.`).join(" ");
  const rows = await showDiscord(page, [
    message({ id: "1", content: late }),
    message({ id: "2", content: early }),
    message({ id: "3", content: many }),
    message({ id: "4", content: "a short engine note" }),
  ]);
  assert.equal(rows[0].getAttribute("data-collapsed"), "true", "the fixture's long message is not folded");
  await typeAndPause(page, "engine");
  const line = excerptOf(rows[0]);
  assert.ok(line, "a folded message with a hit past its fold says nothing about it");
  assert.equal(line.hidden, false);
  assert.match(line.text(), /^Further down: …plain words without it\. Then the engine stalled at noon, and later the engine restarted\. more plain words here\.…$/,
    `the line does not show the hits with words either side: ${line.text()}`);
  assert.deepStrictEqual(line.descendants().filter((n) => n.tagName === "mark").map((n) => n.text()), ["engine", "engine"]);
  // After the text and the count of what its fold hides (`#244 elision-word-count`), before what
  // follows them; and gone from sight while the message is open.
  const order = rows[0].children.map((kid) => kid.className);
  assert.ok(order.indexOf("elided") === order.indexOf("body clamped") + 1 && order.indexOf("search-excerpt") === order.indexOf("elided") + 1,
    `the line is not straight after the text and its count of hidden words: ${order}`);
  await foldButton(rows[0]).click();
  await page.settle();
  assert.equal(line.hidden, true, "the line stayed under an open message, whose hits are in its text");
  await foldButton(rows[0]).click();
  await page.settle();
  assert.equal(line.hidden, false);
  // A hit in the opening words is on screen already, and is not repeated.
  assert.equal(excerptOf(rows[1]), undefined, "a hit the fold shows was repeated under it");
  // Past three places, it says how many more.
  assert.match(excerptOf(rows[2]).text(), /\+2 more$/, `the line does not say how many more: ${excerptOf(rows[2]).text()}`);
  // A message too short to fold has no line.
  assert.equal(excerptOf(rows[3]), undefined);
  // Under URLs only the row shows its links, and the line goes with its text; cleared, it goes.
  assert.match(cssBlock('.messages li[data-links-view="true"] > .search-excerpt'), /display:\s*none !important/);
  await page.el("search-field").setValue("");
  assert.equal(excerptOf(rows[0]), undefined, "the line outlived the search");
  // A tap on it is a tap on the row, which opens the message.
  await typeAndPause(page, "engine");
  await tapRowAt(page, excerptOf(rows[0]));
  assert.equal(rows[0].getAttribute("data-collapsed"), "false", "a tap on the line did not open the message");
});

/** A tap on `node`, inside a row, as a finger makes it: on the row it is in. */
async function tapRowAt(page, node) {
  let row = node;
  while (row && !row.hasClass("discord-message")) row = row.parentNode;
  await row.dispatch("click", { target: node });
  await page.settle();
}

test("`#249 search-highlight`: a redraw with the same search writes nothing, and reads no row's layout", async () => {
  const page = newPage();
  await signIn(page);
  await showDiscord(page, Array.from({ length: 12 }, (_unused, i) =>
    message({ id: String(i + 1), content: i % 2 ? `engine report ${i}` : `${"long words. ".repeat(30)}engine at the end ${i}` })));
  await typeAndPause(page, "engine");
  const marks = page.el("discord-log").descendants().filter((n) => n.tagName === "mark").length;
  assert.ok(marks >= 12, `the fixture marked ${marks} hits`);
  // `#2354`: the marking's growth held the reader's row (owner 370) and the jump offers what came
  // below; the reader takes it, so the redraw below is the one this check is about: the same search
  // over a reader on the newest line.
  if (!page.el("jump-newest").hidden) {
    await page.el("jump-newest").click();
    await page.settle();
  }
  const made = page.createdTags.length;
  const replace = FakeElement.prototype.replaceChildren;
  const rect = FakeElement.prototype.getBoundingClientRect;
  let replaced = 0;
  let measured = 0;
  const list = page.el("discord-log");
  FakeElement.prototype.replaceChildren = function counted(...kids) {
    if (nodeWithinFixture(list, this)) replaced += 1;
    return replace.apply(this, kids);
  };
  FakeElement.prototype.getBoundingClientRect = function counted() {
    if (nodeWithinFixture(list, this)) measured += 1;
    return rect.call(this);
  };
  try {
    // The same query again — a redraw, as a poll's or a keystroke's — and the same rows.
    await page.el("search-field").setValue("engine");
    await page.settle();
    assert.equal(marksPending(page), 0, "the same search put off a marking it has already made");
  } finally {
    FakeElement.prototype.replaceChildren = replace;
    FakeElement.prototype.getBoundingClientRect = rect;
  }
  assert.equal(builtSince(page, made, "mark"), 0, "the same search marked its hits again");
  assert.equal(replaced, 0, "the same search wrote into a row");
  assert.ok(measured <= 4, `the same search read the layout of ${measured} rows`);
});

/**
 * Each row's gap lines as `[id, above, below]`, the words of each or null, for the rows drawing any:
 * the days a line says (`#250 date-separators`) and a day rule of its own left out.
 */
function seamsOf(page, list = "discord-log") {
  const words = (line) => (line ? lineText(line).replace(/ · [^…]+ …$/, " …") : null);
  return page.el(list).children.map((li) => {
    const line = (below) => li.children.find((kid) => kid.hasClass("row-seam") && kid.hasClass("row-seam-below") === below);
    const above = li.getAttribute("data-seam") === "gap" ? line(false) : null;
    const under = li.getAttribute("data-seam-below") === "gap" ? line(true) : null;
    return [li.getAttribute("data-id"), words(above), words(under)];
  }).filter(([, above, below]) => above !== null || below !== null);
}

test("`#249 search-highlight`: a search draws a line in each gap it leaves, counting the messages in it, before the first match and after the last", async () => {
  const page = newPage();
  await signIn(page);
  const messages = authorChannel();
  // 4 and 5 are one combined row: a gap counts messages, not rows.
  messages[4] = { ...messages[4], timestamp: new Date(Date.parse(messages[3].timestamp) + 1500).toISOString(), ...CODER };
  const rows = await showDiscord(page, messages);
  assert.ok(rows.some((li) => li.getAttribute("data-ids") === "4 5"), "the fixture made no combined row");
  assert.deepStrictEqual(seamsOf(page), [], "a line was drawn with no filter on");
  await search(page, "deploy");
  await page.settle();
  // deploy is in 4 (with 5), 8 and 12; 1-3 lead, 6-7 between, 9-11 between, nothing trails.
  assert.deepStrictEqual(seamsOf(page), [
    ["4", "… 3 unmatched messages …", null],
    ["8", "… 2 unmatched messages …", null],
    ["12", "… 3 unmatched messages …", null],
  ]);
  const line = rows.find((li) => li.getAttribute("data-id") === "8").children[0];
  assert.equal(line.className, "row-seam", "the line is not the row's first child, ahead of its message");
  // `#439 search-unmatched-separators`: a gap's line is pressed to show its run, as a run's line is.
  assert.equal(line.tagName, "button", "a gap's line is not a control to a screen reader either");
  assert.match(line.getAttribute("aria-label"), /^Show 2 unmatched messages( · .+)?$/);
  assert.equal(rows.find((li) => li.getAttribute("data-id") === "8").getAttribute("data-seam"), "gap");
  // A trailing gap is drawn below the last match; one message is said as one.
  await page.el("search-field").setValue("step 8");
  assert.deepStrictEqual(seamsOf(page), [["8", "… 7 unmatched messages …", "… 4 unmatched messages …"]]);
  await page.el("search-field").setValue("message 11");
  assert.deepStrictEqual(seamsOf(page), [["11", "… 10 unmatched messages …", "… 1 unmatched message …"]]);
  assert.equal(rows.find((li) => li.getAttribute("data-id") === "11").getAttribute("data-seam-below"), "gap");
  // Cleared, every line goes, and its row's attribute with it.
  await page.el("search-field").setValue("");
  assert.deepStrictEqual(seamsOf(page), [], "a line outlived the search");
  assert.ok(rows.every((li) => li.getAttribute("data-seam") !== "gap" && !li.hasAttribute("data-seam-below")),
    "a row kept the attribute of a gap that went");
  // Whose messages and Links choose rows too, and draw their gaps; Pinned alone is its own list.
  await chooseAuthor(page, "mine");
  assert.deepStrictEqual(seamsOf(page), [
    ["3", "… 2 unmatched messages …", null], ["6", "… 2 unmatched messages …", null],
    ["9", "… 2 unmatched messages …", null], ["12", "… 2 unmatched messages …", null],
  ]);
  await chooseAuthor(page, "everyone");
  await page.el("links-filter").click();
  await page.settle();
  assert.deepStrictEqual(seamsOf(page), [["6", "… 5 unmatched messages …", null], ["7", null, "… 5 unmatched messages …"]]);
});

test("`#249 search-highlight`: the Pinned list draws gaps only while a filter chooses among the pins", async () => {
  const page = newPage();
  const messages = authorChannel();
  for (const n of [2, 3, 4, 8, 11]) page.pinned.set(String(n), storedPin(messages[n - 1], n));
  page.servePinsRevision = true;
  page.pinsRevision = 5;
  await signIn(page);
  await showDiscord(page, messages);
  await showPinned(page);
  assert.deepStrictEqual(seamsOf(page, "pinned-log"), [], "the pins drew a gap where nothing is hidden");
  await page.el("search-field").setValue("deploy");
  assert.deepStrictEqual(seamsOf(page, "pinned-log"), [
    ["4", "… 2 unmatched messages …", null], ["8", null, "… 1 unmatched message …"],
  ]);
});

test("`#249 search-highlight`: a gap never meets a collapsed run, and the lines are drawn in room of their own, quietly; a gap's is a control, a day's is not", async () => {
  const page = newPage();
  await signIn(page);
  const messages = authorChannel();
  for (const m of messages) if (Number(m.id) < 10) page.dealtWith.add(m.id);
  await showDiscord(page, messages);
  await chooseReadMode(page, "Fold read");
  assert.ok(collapsedRows(page).length > 0, "the fixture collapsed nothing");
  assert.deepStrictEqual(seamsOf(page), [], "Fold read drew a gap");
  await search(page, "deploy");
  await page.settle();
  assert.deepStrictEqual(collapsedRows(page), [], "a run stayed collapsed beside a gap");
  assert.deepStrictEqual(seamsOf(page).map(([id]) => id), ["4", "8", "12"]);
  // The stylesheet: fixed room above the row, the line in it, the run's quiet dashed shape.
  assert.match(cssBlock('#discord-log li.discord-message[data-seam="gap"]'), /--seam-room:\s*var\(--gap-room\)/);
  assert.match(cssBlock("#discord-log li.discord-message[data-seam]"), /margin-top:\s*var\(--seam-room\)/);
  assert.match(cssBlock("#discord-log li.discord-message[data-seam-below]"), /margin-bottom:\s*var\(--gap-room\)/);
  const line = cssBlock("#discord-log .row-seam");
  assert.match(line, /position:\s*absolute/);
  assert.match(line, /bottom:\s*calc\(100% \+ 1px\)/);
  assert.match(line, /pointer-events:\s*none/, "a stray tap could land on a day's line");
  // `#439 search-unmatched-separators`: but a gap's line is a button in that shape, and takes its tap.
  assert.match(cssBlock("#discord-log button.row-seam"), /pointer-events:\s*auto/, "a gap's line takes no tap");
  assert.match(cssBlock("#discord-log button.row-seam"), /cursor:\s*pointer/);
  assert.match(line, /color:\s*var\(--muted\)/);
  assert.match(line, /filter:\s*none !important/, "a receding row would drain the line with it");
  assert.match(cssBlock("#discord-log .row-seam::before"), /border-top:\s*1px dashed var\(--edge\)/);
  assert.match(cssBlock("#pinned-log .row-seam"), /position:\s*absolute/, "the Pinned list draws no lines");
  // A row the line is drawn on recedes in its box, as the bookmark's does, so the line keeps its colour.
  assert.match(cssBlock("#discord-log li.discord-message[data-seam][data-who]"), /opacity:\s*1/);
  assert.match(cssBlock("#discord-log li.discord-message[data-seam]::after"), /--row-veil/);
  // ...and the bookmark's line, when it is on the same row, nearer the row, above it.
  assert.match(cssBlock('#discord-log li.discord-message[data-seam][data-bookmark="above"]'),
    /margin-top:\s*calc\(var\(--seam-room\) \+ var\(--bookmark-room\)\)/);
});

test("`#249 search-highlight`: a redraw that changes nothing writes no line, and the lines move with the search", async () => {
  const page = newPage();
  await signIn(page);
  await showDiscord(page, authorChannel());
  await search(page, "deploy");
  await page.settle();
  const lines = page.el("discord-log").descendants().filter((node) => node.hasClass("row-seam"));
  assert.equal(lines.length, 3);
  const set = FakeElement.prototype.setAttribute;
  let written = 0;
  FakeElement.prototype.setAttribute = function counted(name, value) {
    if (name === "data-seam" || name === "data-seam-below" || (lines.includes(this) && name === "aria-label")) written += 1;
    return set.call(this, name, value);
  };
  try {
    await page.el("search-field").setValue("deploy");
    await page.settle();
  } finally {
    FakeElement.prototype.setAttribute = set;
  }
  assert.equal(written, 0, "a redraw that changed nothing wrote the lines again");
  assert.equal(builtSince(page, 0, "div") > 0, true);
  assert.deepStrictEqual(page.el("discord-log").descendants().filter((node) => node.hasClass("row-seam")), lines,
    "the same search made its lines again");
});

test("`#439 search-unmatched-separators`: tapping an unmatched line shows that run, and only that run, until the search changes", async () => {
  const page = newPage();
  await signIn(page);
  const rows = await showDiscord(page, authorChannel());
  await search(page, "deploy");
  await page.settle();
  const shownIds = () => rows.filter((li) => !li.hasClass("search-hidden")).map((li) => li.getAttribute("data-id"));
  assert.deepStrictEqual(shownIds(), ["4", "8", "12"]);
  // The gap above 8 stands for 5, 6 and 7. It is a button, as a collapsed run's line is.
  const line = rows.find((li) => li.getAttribute("data-id") === "8").children
    .find((kid) => kid.hasClass("row-seam") && !kid.hasClass("row-seam-below"));
  assert.equal(line.tagName, "button", "an unmatched line is not a control a tap can open");
  assert.match(line.getAttribute("aria-label"), /^Show 3 unmatched messages/);
  // A finger on the line is on the line, not on the row under it: no hold, no swipe.
  await rows.find((li) => li.getAttribute("data-id") === "8").dispatch("pointerdown",
    { pointerId: 1, pointerType: "touch", clientX: 10, clientY: 10, target: line });
  assert.equal(page.expireTimers(HOLD_MS), 0, "a finger on an unmatched line armed its row's hold");
  await line.click();
  await page.settle();
  assert.deepStrictEqual(shownIds(), ["4", "5", "6", "7", "8", "12"], "the tap did not show exactly its run");
  assert.deepStrictEqual(seamsOf(page), [
    ["4", "… 3 unmatched messages …", null],
    ["12", "… 3 unmatched messages …", null],
  ], "another run's line moved, or the opened one stayed");
  // What the bar counts does not change: shown is not matched.
  assert.match(page.el("search-count").textContent, /^3 of 12 loaded$/);
  // A trailing run opens from the line below its last match.
  await page.el("search-field").setValue("step 8");
  await page.settle();
  assert.deepStrictEqual(shownIds(), ["8"], "changing the search kept a run the old one had opened");
  const below = rows.find((li) => li.getAttribute("data-id") === "8").children
    .find((kid) => kid.hasClass("row-seam") && kid.hasClass("row-seam-below"));
  await below.click();
  await page.settle();
  assert.deepStrictEqual(shownIds(), ["8", "9", "10", "11", "12"]);
  assert.deepStrictEqual(seamsOf(page), [["8", "… 7 unmatched messages …", null]]);
});

test("`#439 search-unmatched-separators`: with Fold read and a search both on, a read run is one unmatched line, and closing the search folds it again", async () => {
  const page = newPage();
  await signIn(page);
  const messages = authorChannel();
  for (const m of messages) if (Number(m.id) < 10) page.dealtWith.add(m.id);
  const rows = await showDiscord(page, messages);
  await chooseReadMode(page, "Fold read");
  assert.ok(collapsedRows(page).length > 0, "the fixture folded nothing");
  await search(page, "deploy");
  await page.settle();
  // One line, the search's: no collapsed run stands beside a gap, read and unmatched alike.
  assert.deepStrictEqual(collapsedRows(page), [], "a read run stayed collapsed under the search");
  assert.deepStrictEqual(seamsOf(page).map(([id]) => id), ["4", "8", "12"]);
  const line = rows.find((li) => li.getAttribute("data-id") === "8").children
    .find((kid) => kid.hasClass("row-seam") && !kid.hasClass("row-seam-below"));
  await line.click();
  await page.settle();
  assert.deepStrictEqual(rows.filter((li) => !li.hasClass("search-hidden")).map((li) => li.getAttribute("data-id")),
    ["4", "5", "6", "7", "8", "12"], "the read messages the line stood for were not shown by it");
  assert.deepStrictEqual(collapsedRows(page), [], "showing them collapsed them again under the search");
  await page.el("search-toggle").click();
  await page.settle();
  assert.deepStrictEqual(seamsOf(page), [], "an unmatched line outlived the search");
  assert.ok(collapsedRows(page).length > 0, "closing the search did not put Fold read back");
});

test("`#439 search-unmatched-separators`: the search stays on screen and its lines are drawn inside a thread opened under it", async () => {
  const page = await threadPage();
  await search(page, "root");
  await page.settle();
  await pickThread(page, "thread:spaces/A/threads/one & two");
  assert.equal(page.el("thread-heading").hidden, false, "the thread did not open");
  assert.equal(page.el("search-field").hidden, false, "the search went off screen inside the thread");
  assert.equal(page.el("search-count").hidden, false, "the count went with it");
  assert.match(page.el("search-count").textContent, /^1 of 2 loaded$/, "the count does not speak for the thread");
  assert.deepStrictEqual(seamsOf(page), [["201", null, "… 1 unmatched message …"]],
    "no line in the thread says what the search leaves out of it");
  const below = page.el("discord-log").children[0].children
    .find((kid) => kid.hasClass("row-seam") && kid.hasClass("row-seam-below"));
  await below.click();
  await page.settle();
  assert.deepStrictEqual(page.el("discord-log").children.filter((li) => !li.hasClass("search-hidden"))
    .map((li) => li.getAttribute("data-id")), ["201", "202"], "the line did not show the thread's rest");
});

test("`#439 search-unmatched-separators`: among the cards a gap counts the messages in its threads, exactly or as at least, and opens", async () => {
  const page = await threadPage();
  await twoColumns(page);
  const cards = page.el("side-cards").children;
  assert.equal(cards.length, 2, "the fixture drew other than its two cards");
  // The first thread is two messages, counted exactly; the second's count is not exact, and this
  // page holds its root and one reply: at least two.
  await search(page, "second");
  await page.settle();
  assert.deepStrictEqual(seamsOf(page, "side-cards"),
    [["spaces/A/threads/another", "… 2 unmatched messages in 1 thread …", null]],
    "the card the search keeps does not say what whole thread it skipped");
  await page.el("search-field").setValue("first");
  await page.settle();
  assert.deepStrictEqual(seamsOf(page, "side-cards"),
    [["spaces/A/threads/one & two", null, "… at least 2 unmatched messages in 1 thread …"]],
    "an inexact thread is not counted as at least what this page holds of it");
  const below = cards.find((li) => li.getAttribute("data-id") === "spaces/A/threads/one & two").children
    .find((kid) => kid.hasClass("row-seam") && kid.hasClass("row-seam-below"));
  assert.equal(below.tagName, "button", "a card gap's line is not a control");
  assert.match(below.getAttribute("aria-label"), /^Show at least 2 unmatched messages in 1 thread$/);
  await below.click();
  await page.settle();
  assert.deepStrictEqual(cards.filter((li) => !li.hasClass("search-hidden") && !li.hidden)
    .map((li) => li.getAttribute("data-id")), ["spaces/A/threads/one & two", "spaces/A/threads/another"],
    "the tap did not show the thread the line stood for");
  assert.deepStrictEqual(seamsOf(page, "side-cards"), [], "the opened card's line stayed");
  // Typing away and back to the same words does not bring the opened run back un-tapped.
  await page.el("search-field").setValue("first thread");
  await page.settle();
  await page.el("search-field").setValue("first");
  await page.settle();
  assert.deepStrictEqual(cards.filter((li) => !li.hasClass("search-hidden") && !li.hidden)
    .map((li) => li.getAttribute("data-id")), ["spaces/A/threads/one & two"],
    "a search typed away and back resurrected an opened card run");
  // The bar still counts matches, not what was shown by hand.
  assert.match(page.el("search-count").textContent, /loaded|thread/);
  await page.el("search-field").setValue("thread root");
  await page.settle();
  assert.deepStrictEqual(seamsOf(page, "side-cards"), [], "a card gap outlived a search that matches both cards");
});

test("`#439 search-unmatched-separators`: the Threads list in one column draws the same lines over its cards", async () => {
  const page = await threadPage();
  await page.el("channel-view-threads").click();
  await page.settle();
  const list = page.el("thread-list");
  assert.equal(list.hidden, false);
  await search(page, "First");
  await page.settle();
  assert.deepStrictEqual(list.children.filter((li) => !li.hasClass("search-hidden"))
    .map((li) => li.getAttribute("data-context-id")), ["spaces/A/threads/one & two"]);
  const first = list.children[0];
  const below = first.children.find((kid) => kid.hasClass("row-seam") && kid.hasClass("row-seam-below"));
  assert.ok(below, "no line under the kept card counts the thread left out");
  assert.equal(lineText(below), "… at least 2 unmatched messages in 1 thread …");
  assert.equal(first.getAttribute("data-seam-below"), "gap");
  await below.click();
  await page.settle();
  assert.deepStrictEqual(list.children.filter((li) => !li.hasClass("search-hidden"))
    .map((li) => li.getAttribute("data-context-id")),
    ["spaces/A/threads/one & two", "spaces/A/threads/another"], "the tap did not show the other thread's card");
  await page.el("search-toggle").click();
  await page.settle();
  assert.ok(list.children.every((li) => li.getAttribute("data-seam") !== "gap" && !li.hasAttribute("data-seam-below")),
    "a card kept a gap's mark after the search closed");
  // The stylesheet: a card keeps a gap's room above itself, and the line stands in it.
  assert.match(cssBlock('#thread-list .thread-card[data-seam="gap"]'), /margin-top:\s*var\(--gap-room\)/);
  assert.match(cssBlock("#side-cards .row-seam.card-seam"), /position:\s*absolute/);
  assert.match(cssBlock("#side-cards .row-seam.card-seam::before"), /border-top:\s*1px dashed var\(--edge\)/);
});

test("`#249 search-highlight`: the cards of the right column are marked where the search finds them", async () => {
  const page = await threadPage();
  await twoColumns(page);
  await typeAndPause(page, "root");
  const cards = page.el("side-cards").children.filter((li) => !li.hasClass("search-hidden"));
  assert.ok(cards.length > 0, "no card matched the fixture's search");
  for (const card of cards) {
    const text = card.descendants().find((node) => node.hasClass("side-card-text"));
    assert.deepStrictEqual(text.descendants().filter((node) => node.tagName === "mark").map((node) => node.text()), ["root"],
      `a card's text is not marked: ${text.text()}`);
  }
  await page.el("search-toggle").click();
  await page.settle();
  assert.equal(page.el("side-cards").descendants().filter((node) => node.tagName === "mark").length, 0, "a card kept its mark");
});

// --- searching further back -------------------------------------------------------------------------
//
// `#262 search-load-older`. The owner, 2026-10-12: "searching for a term XYZ in two column view found
// zero hits; in one column, scrolling up while searching loaded older pages and found 3 ... 2 column
// view should not PRECLUDE loading hits". These check the page's half: Hide read stepping aside under a
// filter, the count in messages, and the bounded walk the step-back control and Enter start.

test("`#262 search-load-older`: Hide read steps aside while a filter chooses rows, and comes back when the search closes", async () => {
  const page = newPage();
  const data = threadData();
  page.threadingSupported = true;
  page.threads = data.threads;
  // The announcement is read: Hide read leaves it out.
  page.dealtWith = new Set(["200"]);
  await signIn(page);
  await showDiscord(page, data.messages);
  await chooseReadMode(page, "Fold read");
  assert.equal(rowWithId(page, "200").getAttribute("data-archived"), "true", "Fold read did not draw the read message as read");
  // A search for it: read, and found, greyed as read rows are.
  await search(page, "announcement");
  await page.settle();
  const found = rowWithId(page, "200");
  assert.ok(found && !found.hasClass("search-hidden"), "the read match was not drawn under the search");
  assert.equal(found.getAttribute("data-archived"), "true", "the read match is not drawn as read");
  assert.equal(page.el("search-empty").hidden, true, "the list said nothing matched");
  assert.equal(page.el("todo-filter-label").text(), "Fold read", "the read mode the reader chose changed");
  assert.equal(savedUiState(page).read, "fold", "the read mode kept on this device changed");
  // Another keystroke is no redraw: only the first term and the last flip it.
  const drawn = rowWithId(page, "200");
  await search(page, "announcement main");
  await page.settle();
  assert.equal(rowWithId(page, "200"), drawn, "a keystroke under the search drew the list again");
  // Closed, Hide read is back.
  await page.el("search-toggle").click();
  await page.settle();
  assert.equal(rowWithId(page, "200").getAttribute("data-archived"), "true", "closing the search did not draw the read message as read");
  // Links and whose messages are filters choosing rows too.
  await search(page, "");
  await page.el("author-filter").click();
  await page.settle();
  await page.el("author-filter").click();
  await page.settle();
  assert.equal(authorState(page)[0], "theirs");
  assert.ok(scopeShown(page).includes("200"), "Theirs under Fold read left a read message of theirs out");
});

test("`#262 search-load-older`: the count is in messages, so what is shown and the gaps' lines add up to it", async () => {
  const page = newPage();
  await signIn(page);
  await showDiscord(page, [
    message({ id: "8600000000000000001", content: "first half of a long post about the engine", timestamp: "2026-08-19T04:31:00.000Z" }),
    message({ id: "8600000000000000002", content: "second half of it", timestamp: "2026-08-19T04:31:01.000Z" }),
    message({ id: "8600000000000000003", content: "lunch", timestamp: "2026-08-19T05:31:00.000Z" }),
    message({ id: "8600000000000000004", content: "dinner", timestamp: "2026-08-19T06:31:00.000Z" }),
  ]);
  assert.equal(page.el("discord-log").children.length, 3, "the fixture did not combine the post's halves");
  await search(page, "engine");
  await page.settle();
  assert.equal(page.el("search-count").textContent, "2 of 4 loaded", "a combined row was counted as one");
});

/** A read held until `open()`. */
function searchHold() {
  let open = () => {};
  const promise = new Promise((resolve) => { open = resolve; });
  return { promise, open };
}

/** The rows of `list` the filters let through, by id. */
const matchedIds = (page, list = "discord-log") =>
  page.el(list).children.filter((li) => !li.hidden && !li.hasClass("search-hidden")).map((li) => li.getAttribute("data-id"));

const SEARCH_OLDER_PAGES = sourceConstant("SEARCH_OLDER_PAGES");
const SEARCH_OLDER_TAP_MS = sourceConstant("SEARCH_OLDER_TAP_MS");

/** The older reads so far. */
const searchReads = (page) => page.pagesServed.filter((path) => /[?&]before=/.test(path));

/** Let a walk run to its end. */
async function settleWalk(page) {
  for (let i = 0; i < 40; i += 1) await page.settle();
}

/** A page signed in on `searchHistory`'s channel, at its newest page. */
async function searchPage(options = {}) {
  const page = newPage();
  const all = searchHistory(page, options);
  await signIn(page);
  await showDiscord(page, page.messages);
  return { page, all };
}

test("`#262 search-load-older`: while a filter chooses rows the step back offers to search further back, naming the day it reaches", async () => {
  const { page, all } = await searchPage({ content: (i) => (i === 2 ? "the engine stalled" : `message ${i}`) });
  const chip = page.el("load-older");
  assert.equal(chip.hidden, false);
  assert.equal(chip.textContent, "Older messages", "the step back offered a search with no filter on");
  assert.equal(chip.getAttribute("aria-label"), null);
  await search(page, "engine");
  await page.settle();
  const day = searchMoment(page, all[20].timestamp);
  assert.equal(chip.textContent, `Search before ${day}`);
  assert.equal(chip.disabled, false);
  assert.match(chip.getAttribute("aria-label"),
    /^Search before .+: fetches up to 250 older messages from vibe-talk and searches them here\. Enter in the search field does the same\.$/);
  // `#578 search-status-clarity`. The empty sentence says how many it searched, where, and how far
  // back with no gaps: a list read back from the newest page by cursor is one stretch.
  assert.equal(page.el("search-empty").hidden, false);
  assert.equal(page.el("search-empty").textContent,
    `Searched 4 messages in this browser, a complete history back to ${day} (no gaps). None match.`);
  assert.equal(page.el("search-in-all").hidden, true, "Search All was offered where there are no threads");
  // Links alone is a filter choosing rows; so is whose messages.
  await search(page, "");
  await page.settle();
  assert.equal(chip.textContent, "Older messages", "an open search with nothing typed offered a search");
  await page.el("links-filter").click();
  await page.settle();
  assert.equal(chip.textContent, `Search before ${day}`, "Links alone did not offer a search further back");
  await page.el("links-filter").click();
  await page.el("author-filter").click();
  await page.settle();
  assert.equal(chip.textContent, `Search before ${day}`, "Mine alone did not offer a search further back");
  // Over the Pinned list there is nothing older to find.
  await togglePinned(page);
  await page.settle();
  assert.equal(chip.hidden, true, "the step back was offered over the Pinned list");
  // A thumb's target: the 44px square drawn as nothing.
  assert.match(cssBlock("#load-older::after"), /inset:\s*min\(0px, calc\(\(100% - 2\.75rem\) \/ 2\)\)/);
  assert.match(cssBlock("#side-older::after"), /content:\s*""/);
  assert.match(cssBlock("#load-older"), /position:\s*relative/);
});

test("`#262 search-load-older`: a tap reads older pages until one brings three new matches, and says what it found under the step back", async () => {
  const hits = new Set([25, 21, 17, 16]);
  const { page, all } = await searchPage({ pages: 8, content: (i) => (hits.has(i) ? `engine note ${i}` : `message ${i}`) });
  await search(page, "engine");
  await page.settle();
  assert.deepStrictEqual(matchedIds(page), []);
  await page.el("load-older").click();
  await settleWalk(page);
  assert.equal(searchReads(page).length, 3, "the walk did not stop at the end of the page that brought the third match");
  assert.deepStrictEqual(matchedIds(page), [16, 17, 21, 25].map((i) => all[i].id));
  const day = searchMoment(page, all[16].timestamp);
  assert.equal(page.el("search-older-note").hidden, false);
  assert.equal(page.el("search-older-note").textContent,
    `Found 4 more matches among 12 older messages from vibe-talk, back to ${day}.`);
  assert.match(HTML_CODE, /<p id="search-older-note" class="hint search-older-note" role="status" hidden><\/p>/);
  assert.match(HTML_CODE, /<p id="side-search-older-note" class="hint search-older-note" role="status" hidden><\/p>/);
  assert.equal(page.el("load-older").textContent, `Search before ${day}`);
  assert.equal(page.el("search-empty").hidden, true);
  // Nothing of it went to the floating status line.
  assert.ok(page.el("status-line").hidden || !/Found/.test(page.el("status").textContent), "the walk's result went to the status line");
  // The note stays while the search does; another search takes it away.
  await page.el("links-filter").click();
  await page.settle();
  assert.equal(page.el("search-older-note").hidden, true, "a change of filter left the last walk's note up");
  // The count is in messages: every match, of everything loaded.
  await page.el("links-filter").click();
  await page.settle();
  assert.equal(page.el("search-count").textContent, "4 of 16 loaded");
});

test("`#262 search-load-older`: a walk reads at most five pages, and one that finds nothing says how far back in the empty sentence", async () => {
  const { page, all } = await searchPage({ pages: 10 });
  await search(page, "engine");
  await page.settle();
  await page.el("load-older").click();
  await settleWalk(page);
  assert.equal(searchReads(page).length, SEARCH_OLDER_PAGES, "the walk was not bounded");
  // `#578 search-status-clarity`. A press that found nothing says what it fetched, and from where: over a
  // list the search had emptied it used to say nothing, and the owner took it for a press that did nothing.
  const back = searchMoment(page, all[16].timestamp);
  assert.equal(page.el("search-older-note").hidden, false, "a walk that found nothing said nothing");
  assert.equal(page.el("search-older-note").textContent,
    `None of the 20 older messages from vibe-talk, back to ${back}, match.`);
  assert.equal(page.el("search-empty").textContent,
    `Searched 24 messages in this browser, a complete history back to ${back} (no gaps). None match.`);
  assert.equal(page.el("load-older").textContent, `Search before ${back}`, "the control did not move back");
  // Another tap is another walk, from where this one stopped.
  await page.el("load-older").click();
  await settleWalk(page);
  assert.equal(searchReads(page).length, SEARCH_OLDER_PAGES + 4, "the second tap did not walk on to the start");
  assert.equal(page.el("load-older").hidden, true);
  const first = searchMoment(page, all[0].timestamp);
  assert.equal(page.el("search-older-note").textContent,
    `Reached the start of this channel (${first}); none of the 16 older messages from vibe-talk match.`);
  assert.equal(page.el("search-empty").textContent,
    `Searched all 40 messages of this channel in this browser, back to the first one (${first}). None match.`);
});

test("`#262 search-load-older`: the walk starts no page its last page's time says would end past fifteen seconds", async () => {
  const { page, all } = await searchPage({ pages: 10, content: (i) => (i === 33 ? "engine" : `message ${i}`) });
  page.olderTakes = 6000;
  await search(page, "engine");
  await page.settle();
  await page.el("load-older").click();
  await settleWalk(page);
  assert.equal(searchReads(page).length, 2, "a page that would end past the budget was started");
  assert.equal(page.el("search-older-note").textContent,
    `Found 1 more match among 8 older messages from vibe-talk in 15 s, back to ${searchMoment(page, all[28].timestamp)}.`);
});

test("`#262 search-load-older`: Enter in the search field walks back where the step back offers it, and not while composing", async () => {
  const { page } = await searchPage({ pages: 10 });
  await search(page, "");
  let event = await press(page, page.el("search-field"), "Enter");
  assert.equal(searchReads(page).length, 0, "Enter with nothing typed read older pages");
  await page.el("search-field").setValue("engine");
  await page.settle();
  event = await press(page, page.el("search-field"), "Enter", { isComposing: true });
  await settleWalk(page);
  assert.equal(searchReads(page).length, 0, "Enter that an input method was composing with walked back");
  event = await press(page, page.el("search-field"), "Enter");
  assert.equal(event.defaulted, false, "the field's Enter was left to the page's keys");
  await settleWalk(page);
  assert.equal(searchReads(page).length, SEARCH_OLDER_PAGES, "Enter in the field did not search further back");
  // The list of keys says so.
  assert.ok(page.el("keyboard-keys").text().includes("In the search field: search older messages"), "the list of keys does not name Enter in the search field");
});

test("`#262 search-load-older`: Stop aborts the read on the wire, says Stopping… until it settles, and is no failure; a second tap at once is the same tap", async () => {
  const { page } = await searchPage({ pages: 10 });
  page.enableAbort();
  await search(page, "engine");
  await page.settle();
  const chip = page.el("load-older");
  page.olderHold = searchHold();
  void chip.click();
  await page.settle();
  assert.equal(chip.textContent, "Fetching older messages… · Stop");
  assert.equal(chip.disabled, false);
  // A double tap does not stop the walk it started.
  void chip.click();
  await page.settle();
  assert.equal(chip.textContent, "Fetching older messages… · Stop", "a second tap at once stopped the walk");
  page.setClock(page.clock() + SEARCH_OLDER_TAP_MS);
  void chip.click();
  assert.equal(chip.textContent, "Stopping…");
  assert.equal(chip.disabled, true);
  assert.equal(page.olderOptions[0].signal.aborted, true, "Stop did not abort the read on the wire");
  await settleWalk(page);
  assert.equal(searchReads(page).length, 1, "the walk read on after Stop");
  assert.equal(page.el("error").hidden, true, "Stop was reported as a failure");
  assert.match(chip.textContent, /^Search before /);
  assert.equal(chip.disabled, false);
  assert.equal(page.el("search-older-note").textContent, "Stopped before any older messages arrived.");
});

test("`#262 search-load-older`: a message arriving mid-walk that matches neither stops it nor counts as found", async () => {
  const { page, all } = await searchPage({ pages: 10, content: (i) => (i === 30 ? "engine trouble" : `message ${i}`) });
  const stream = page.stream();
  await search(page, "engine");
  await page.settle();
  page.olderHold = searchHold();
  const hold = page.olderHold;
  void page.el("load-older").click();
  await page.settle();
  await deliver(page, stream, sseMessage(message({ id: "8700000000000009999", content: "engine is back",
    timestamp: new Date(Date.UTC(2026, 7, 19, 13, 0, 0)).toISOString() })));
  assert.ok(matchedIds(page).includes("8700000000000009999"), "the live match is not shown");
  hold.open();
  await settleWalk(page);
  assert.equal(searchReads(page).length, SEARCH_OLDER_PAGES, "a live match stopped the walk, or one older match did");
  assert.equal(page.el("search-older-note").textContent,
    `Found 1 more match among 20 older messages from vibe-talk, back to ${searchMoment(page, all[16].timestamp)}.`);
});

test("`#262 search-load-older`: the step back holds still while the matches open under it, behind a line counting what they skip", async () => {
  const { page, all } = await searchPage({ pages: 8, content: (i) => (i === 22 ? "engine" : longMessage(`message ${i}`)) });
  await search(page, "engine");
  await page.settle();
  const area = page.el("scroll-area");
  const chip = page.el("load-older");
  const top = chip.getBoundingClientRect().top;
  await chip.click();
  await settleWalk(page);
  assert.deepStrictEqual(matchedIds(page), [all[22].id]);
  assert.equal(area.scrollTop, 0, "the walk moved the reader off the head of the list");
  assert.equal(chip.getBoundingClientRect().top, top, "the step back moved while the matches arrived");
  // `#250`'s line before the first match counts the unmatched messages between, the walked ones too.
  assert.deepStrictEqual(seamsOf(page), [[all[22].id, "… 14 unmatched messages …", "… 9 unmatched messages …"]]);
  // `#249`'s marks are on what it found.
  await press(page, page.el("search-field"), "Enter");
  assert.ok(rowWithId(page, all[22].id).descendants().some((node) => node.tagName === "mark" || node.tagName === "MARK"),
    "the match found further back is not marked");
});

/** Two columns over `threadHistory`'s channel, the long thread selected on the right. */
async function sideThreadPage(options = {}) {
  const page = newPage();
  const all = threadHistory(page, options);
  page.enableAbort();
  await signIn(page);
  await showDiscord(page, page.messages);
  await twoColumns(page);
  await openerOf(cardRow(page, page.threads[0].id)).click();
  await page.settle();
  assert.equal(page.el("side-pane").hidden, false, "the thread did not open on the right");
  return { page, all };
}

test("`#262 search-load-older`: in two columns the right column's thread walks its own older replies, from its own control", async () => {
  const { page, all } = await sideThreadPage({ content: (i) => (i === 3 ? "the engine reply" : `reply ${i}`) });
  await search(page, "engine");
  await page.settle();
  // Main holds the first message alone, and says so.
  assert.equal(page.el("search-empty").hidden, false);
  assert.match(page.el("search-empty").textContent, / Main shows a thread when a reply held here matches; All may hold more replies\.$/);
  assert.equal(page.el("search-in-all").hidden, true, "Search All was offered in two columns");
  const chip = page.el("side-older");
  assert.equal(chip.hidden, false);
  assert.equal(chip.textContent, `Search replies before ${searchMoment(page, all[21].timestamp)}`);
  await chip.click();
  await settleWalk(page);
  assert.deepStrictEqual(matchedIds(page, "side-log"), [all[3].id], "the thread's walk did not find its older reply");
  assert.match(page.el("side-search-older-note").textContent, /^Found 1 more match among \d+ older messages from vibe-talk, /);
  assert.equal(page.el("search-older-note").hidden, true, "the left column said what the right one found");
  // Enter walks the column that holds the keys: the left, given them back by [, which has nothing older
  // to search. (The card's replies button handed them to the right, `#298 thread-card-header`.)
  const reads = page.olderOptions.length;
  await press(page, page.el("side-scroll"), "[");
  await press(page, page.el("search-field"), "Enter");
  await settleWalk(page);
  assert.equal(page.olderOptions.length, reads, "Enter walked a column the keys are not in");
});

test("`#262 search-load-older`: closing the right column's thread, or leaving two columns, ends its walk where it is", async () => {
  for (const end of ["close", "narrow"]) {
    const { page } = await sideThreadPage();
    await search(page, "engine");
    await page.settle();
    page.olderHold = searchHold();
    const hold = page.olderHold;
    void page.el("side-older").click();
    await page.settle();
    assert.equal(page.el("side-older").textContent, "Fetching older messages… · Stop");
    if (end === "close") await page.el("side-close").click();
    else await page.setDesk(false);
    await page.settle();
    assert.equal(page.olderOptions[0].signal.aborted, true, `${end}: the read on the wire went on`);
    hold.open();
    await settleWalk(page);
    assert.equal(page.olderOptions.length, 1, `${end}: the walk read on into a list nobody sees`);
    assert.equal(page.el("side-search-older-note").hidden, true, `${end}: the ended walk wrote its note`);
    assert.equal(page.el("error").hidden, true, `${end}: the ended walk was reported as a failure`);
  }
});

test("`#262 search-load-older`: Hide read steps aside under the search, so a walk finds the read messages it reads", async () => {
  const page = newPage();
  const all = searchHistory(page, { threads: true, pages: 8, content: (i) => (i === 17 ? "engine log" : `message ${i}`) });
  // Everything is read but the newest page.
  page.dealtWith = new Set(all.slice(0, 28).map((m) => m.id));
  await signIn(page);
  await showDiscord(page, page.messages);
  await chooseReadMode(page, "Fold read");
  await search(page, "engine");
  await page.settle();
  assert.match(page.el("load-older").textContent, /^Search before /, "the walk was not offered under Hide read");
  await page.el("load-older").click();
  await settleWalk(page);
  assert.deepStrictEqual(matchedIds(page), [all[17].id], "the walk under Hide read did not find a read match");
  assert.equal(rowWithId(page, all[17].id).getAttribute("data-archived"), "true");
  assert.equal(page.el("search-older-note").textContent,
    `Found 1 more match among 20 older messages from vibe-talk, back to ${searchMoment(page, all[8].timestamp)}.`);
  // Closed, the search gives the list back to Hide read.
  await page.el("search-toggle").click();
  await page.settle();
  assert.ok(scopeShown(page).includes(all[28].id) && collapsedRows(page).length >= 0, "Fold read did not come back");
});

test("`#262 search-load-older`: a change to the search ends the walk, and aborts its read on the wire", async () => {
  const { page } = await searchPage({ pages: 10 });
  page.enableAbort();
  await search(page, "engine");
  await page.settle();
  page.olderHold = searchHold();
  const hold = page.olderHold;
  void page.el("load-older").click();
  await page.settle();
  await page.el("search-field").setValue("engine room");
  await page.settle();
  assert.equal(page.olderOptions[0].signal.aborted, true, "typing left the walk's read on the wire");
  hold.open();
  await settleWalk(page);
  assert.equal(searchReads(page).length, 1, "the walk read on under a search that had changed");
  assert.match(page.el("load-older").textContent, /^Search before /);
  assert.equal(page.el("search-older-note").hidden, true);
});

test("`#262 search-load-older`: under a filter the scroll's own step back gives way to the walk, and one already on the wire is the walk's first page", async () => {
  const { page } = await searchPage({ pages: 10 });
  await search(page, "engine");
  await page.settle();
  // At the head of the list the search emptied, a scroll reads nothing by itself: the walk is bounded,
  // and the reader's, and a page drawn and hidden there must not fire the next step on its own.
  page.el("scroll-area").scrollTop = 0;
  await page.el("scroll-area").dispatch("scroll");
  await page.settle();
  assert.equal(searchReads(page).length, 0, "a scroll under the search read an older page by itself");
  // The help says so: it is the way the owner found older matches before, and it is gone under a filter.
  assert.match(HTML_CODE, /while a search, Links or whose messages is on, scrolling to\s+the top of the list loads nothing by itself/);
  // With nothing typed it steps back as ever; typed while that step is on the wire, a tap takes it as
  // the walk's first page, and the control is not greyed out meanwhile.
  await page.el("search-field").setValue("");
  await page.settle();
  page.olderHold = searchHold();
  const hold = page.olderHold;
  page.el("scroll-area").scrollTop = 0;
  await page.el("scroll-area").dispatch("scroll");
  await page.settle();
  assert.equal(searchReads(page).length, 1, "scrolling to the head took no step back");
  await page.el("search-field").setValue("engine");
  await page.settle();
  assert.match(page.el("load-older").textContent, /^Search before /);
  assert.equal(page.el("load-older").disabled, false, "the step back was greyed out under the scroll's step");
  void page.el("load-older").click();
  await page.settle();
  assert.equal(page.el("load-older").textContent, "Fetching older messages… · Stop");
  hold.open();
  await settleWalk(page);
  assert.equal(searchReads(page).length, SEARCH_OLDER_PAGES, "the scroll's step was not the walk's first page");
});

test("`#262 search-load-older`: a card that shows its thread's summary is found by what the thread's first message says too", async () => {
  const page = newPage();
  const data = threadData();
  const [first] = data.threads;
  first.display_name = "runner-wedged";
  first.summary = "The overnight runner hung and was restarted by hand.";
  page.threadingSupported = true;
  page.threads = data.threads;
  await signIn(page);
  await showDiscord(page, data.messages);
  await twoColumns(page);
  const shown = () => page.el("side-cards").children.filter((li) => !li.hidden && !li.hasClass("search-hidden"))
    .map((li) => li.getAttribute("data-id"));
  await search(page, "first thread root");
  await page.settle();
  assert.deepStrictEqual(shown(), [first.id], "a summed-up thread was not found by its first message's words");
  assert.equal(replyHint(page, first.id), null, "a card found by its first message said it was found in its replies");
  // The summary still finds it, and a card showing its first message is not searched for it twice.
  await page.el("search-field").setValue("overnight runner");
  await page.settle();
  assert.deepStrictEqual(shown(), [first.id]);
  assert.equal(page.el("side-cards").children[1].getAttribute("data-search").split("second thread root").length, 2);
});

test("`#262 search-load-older`: in one column on Main a search nothing matches offers All, which has the replies, and keeps the search", async () => {
  const page = await threadPage("main");
  // `#606 server-side-search`: in Main a thread stands for its replies, so a word only replies say
  // keeps their roots, and All is not offered over them.
  await search(page, "answer");
  await page.settle();
  assert.deepStrictEqual(matchedIds(page), ["201", "203"], "Main did not keep the roots whose replies match");
  assert.equal(page.el("search-in-all").hidden, true, "Search All was offered over matches");
  await page.el("search-field").setValue("kestrel");
  await page.settle();
  assert.deepStrictEqual(matchedIds(page), []);
  assert.equal(page.el("search-empty").hidden, false);
  assert.match(page.el("search-empty").textContent, /^Searched .+ in this browser.+ None match\. Main shows a thread when a reply held here matches; All may hold more replies\.$/);
  const all = page.el("search-in-all");
  assert.equal(all.hidden, false, "Main offered no way to the replies");
  assert.equal(all.textContent, "Search All — thread replies too");
  await all.click();
  await page.settle();
  assert.equal(page.el("thread-select").value, "flat", "Search All did not open All");
  assert.equal(page.el("search-field").value, "kestrel", "Search All dropped the search");
  assert.deepStrictEqual(matchedIds(page), [], "All found what nothing held says");
  await page.el("search-field").setValue("answer");
  await page.settle();
  assert.deepStrictEqual(matchedIds(page), ["202", "204"], "All did not show the replies the search finds");
  assert.equal(all.hidden, true, "Search All stayed up once there were matches");
  // Not offered while something on Main matches, nor with nothing typed.
  await pickThread(page, "main");
  await page.el("search-field").setValue("root");
  await page.settle();
  assert.equal(all.hidden, true, "Search All was offered over matches");
  await page.el("search-field").setValue("");
  await page.settle();
  assert.equal(all.hidden, true, "Search All was offered with nothing typed");
});

test("`#262 search-load-older`: a page that fails ends the walk, said where every failed read is and on the status line", async () => {
  const { page } = await searchPage({ pages: 10 });
  await search(page, "engine");
  await page.settle();
  const serve = page.channelPage;
  let reads = 0;
  page.channelPage = async (path, options) => {
    if (/[?&]before=/.test(String(path)) && ++reads === 2) return json(502, { error: "chat_error", detail: "the provider returned HTTP 502" });
    return serve(path, options);
  };
  await page.el("load-older").click();
  await settleWalk(page);
  assert.equal(reads, 2, "the walk read on after a page failed");
  assert.equal(page.el("error").hidden, false, "the failed page was not reported");
  assert.equal(page.el("status").textContent, "Could not search further back — try again.");
  assert.match(page.el("load-older").textContent, /^Search before /);
  // `#578 search-status-clarity`. And under the control, until the search changes, with the reason.
  assert.equal(page.el("search-older-note").hidden, false);
  assert.match(page.el("search-older-note").textContent, new RegExp("^vibe-talk could not get older messages: " +
    "the provider returned HTTP 502\\. Before that, 4 older messages from vibe-talk, back to .+\\. " +
    "Press the button again to retry\\.$"));
});

test("`#2843`: a pending older step spends none of a search walk's pages, and the walk goes on when the event lands it", async () => {
  const { page } = await searchPage({ pages: 10 });
  await search(page, "engine");
  await page.settle();
  const serve = page.channelPage;
  const attempts = [];
  let pending = true;
  page.channelPage = async (path, options) => {
    const before = /[?&]before=([^&]+)/.exec(String(path));
    if (before) {
      attempts.push(decodeURIComponent(before[1]));
      if (pending) {
        return json(200, { channel: CHANNEL, messages: [], has_more: true,
          next_before: decodeURIComponent(before[1]), refresh_failed: "cache-first", older_pending: true });
      }
    }
    return serve(path, options);
  };
  void page.el("load-older").click();
  await page.settle();
  assert.equal(attempts.length, 1, "a pending step was re-asked at once, spending pages at one cursor");
  assert.equal(page.el("search-older-note").hidden, true, "a pending walk ended with a note");
  // The server's walk ends; its event retakes the step, and the search walk
  // that was waiting on it reads its whole budget of landed pages.
  pending = false;
  await deliver(page, page.stream(),
    `event: older\ndata: ${JSON.stringify({ channel_id: CHANNEL.id, view: "main", before: attempts[0], ok: true })}\n\n`);
  await page.settle();
  await passTime(page, 1000);
  await settleWalk(page);
  assert.equal(searchReads(page).length, SEARCH_OLDER_PAGES,
    "the pending answer spent one of the walk's pages");
  assert.equal(attempts.length, SEARCH_OLDER_PAGES + 1, "the walk asked for other than its pages and the one pending step");
  assert.match(page.el("search-older-note").textContent, /^None of the 20 older messages from vibe-talk/);
});

test("`#2843`: a backed-off older step fails a search walk at once, never ends it as done", async () => {
  const { page } = await searchPage({ pages: 10 });
  await search(page, "engine");
  await page.settle();
  const serve = page.channelPage;
  let attempts = 0;
  page.channelPage = async (path, options) => {
    const before = /[?&]before=([^&]+)/.exec(String(path));
    if (before) {
      attempts += 1;
      return json(200, { channel: CHANNEL, messages: [], has_more: true,
        next_before: decodeURIComponent(before[1]), refresh_failed: "cache-first" });
    }
    return serve(path, options);
  };
  await page.el("load-older").click();
  await settleWalk(page);
  assert.equal(attempts, 1, "a backed-off step was re-asked through the walk's budget");
  assert.equal(page.el("status").textContent, "Could not search further back — try again.");
  assert.match(page.el("search-older-note").textContent,
    /^vibe-talk could not get older messages: .*backing off\. Nothing older was searched\. Press the button again to retry\.$/);
});

test("`#262 search-load-older`: a finger on the glass holds the walk's next page until it lifts", async () => {
  const { page } = await searchPage({ pages: 10 });
  await search(page, "engine");
  await page.settle();
  const area = page.el("scroll-area");
  await area.dispatch("touchstart", touchAt(300, 100));
  void page.el("load-older").click();
  await settleWalk(page);
  assert.equal(searchReads(page).length, 0, "the walk read a page under a finger");
  assert.ok(page.expireTimers(sourceConstant("PULL_WAIT_MS")) > 0, "the walk is not waiting for the finger");
  await settleWalk(page);
  assert.equal(searchReads(page).length, 0, "the walk read a page under a finger");
  await area.dispatch("touchend");
  page.expireTimers(sourceConstant("PULL_WAIT_MS"));
  await settleWalk(page);
  assert.equal(searchReads(page).length, SEARCH_OLDER_PAGES, "the walk did not go on once the finger lifted");
});

test("`#262 search-load-older`: Search All goes when two columns come, and a press left on it does not make the left column All", async () => {
  const page = await threadPage("main");
  await search(page, "kestrel");
  await page.settle();
  const all = page.el("search-in-all");
  assert.equal(all.hidden, false, "Main offered no way to the replies");
  // The left column was Main already, so nothing searched it again as two columns came.
  await twoColumns(page);
  assert.equal(all.hidden, true, "Search All stayed up in two columns");
  // A press that reaches it anyway, as a tap a moment late would, leaves the left column Main.
  await all.click();
  await page.settle();
  assert.ok(inTwoColumns(page), "the press left two columns");
  assert.equal(page.el("thread-select").value, "columns", "the press made the left column of two All");
  assert.deepStrictEqual(matchedIds(page), [], "the left column of two drew the replies");
  assert.equal(all.hidden, true);
});

test("`#262 search-load-older`: back in one column on Main, a search that still matches nothing offers Search All at once", async () => {
  const page = await threadPage("main");
  await twoColumns(page);
  await search(page, "kestrel");
  await page.settle();
  const all = page.el("search-in-all");
  assert.equal(all.hidden, true, "Search All was offered in two columns");
  assert.match(page.el("search-empty").textContent, / Main shows a thread when a reply held here matches; All may hold more replies\.$/);
  // One column again, in Main, the view last chosen in one: nothing reads or searches it again.
  await page.el("column-toggle").click();
  await page.settle();
  assert.ok(!inTwoColumns(page));
  assert.equal(page.el("thread-select").value, "main");
  assert.equal(all.hidden, false, "Search All waited for another keystroke after two columns went");
  await all.click();
  await page.settle();
  assert.equal(page.el("thread-select").value, "flat", "Search All did not open All");
  assert.deepStrictEqual(matchedIds(page), [], "All found what nothing held says");
  assert.equal(page.el("search-field").value, "kestrel", "Search All dropped the search");
  // ...and the narrow window's way out of two columns does the same.
  const second = await threadPage("main");
  await twoColumns(second);
  await search(second, "kestrel");
  await second.settle();
  await second.setDesk(false);
  assert.equal(second.el("search-in-all").hidden, false, "a window narrowed to one column on Main did not offer Search All");
});

/**
 * `#262 search-load-older`. A channel whose newest page is eight long messages that all say "engine",
 * so the list of matches is taller than the window, and three short older matches two pages back.
 */
async function matchesOnScreen(threads = false) {
  const older = new Set([37, 30, 25]);
  const made = await searchPage({ pages: 6, size: 8, threads,
    content: (i) => (i >= 40 ? longMessage(`engine ${i}`) : older.has(i) ? `engine ${i}` : `message ${i}`) });
  await search(made.page, "engine");
  await made.page.settle();
  return made;
}

test("`#262 search-load-older`: scrolled a little with matches on screen, the step back holds still and the older matches open under it", async () => {
  const { page, all } = await matchesOnScreen();
  const area = page.el("scroll-area");
  const chip = page.el("load-older");
  // The step back is a little way down the list, under the channel's line, and in view.
  const head = chip.getBoundingClientRect().top + area.scrollTop;
  assert.ok(head > 2, "the fixture has nothing above the step back, so this proves nothing");
  area.scrollTop = Math.floor(head / 2);
  await area.dispatch("scroll");
  await page.settle();
  const at = area.scrollTop;
  const top = chip.getBoundingClientRect().top;
  assert.ok(at > 1 && top > 0, "the step back is not in view at a scroll position off the head");
  const below = rowWithId(page, all[40].id).getBoundingClientRect().top;
  assert.ok(below < area.clientHeight, "no match is on screen, so this proves nothing");
  await chip.click();
  await settleWalk(page);
  assert.equal(searchReads(page).length, 2, "the walk did not stop at the page that brought the third match");
  assert.deepStrictEqual(matchedIds(page).slice(0, 3), [25, 30, 37].map((i) => all[i].id));
  assert.equal(chip.getBoundingClientRect().top, top, "the step back moved while the matches opened under it");
  assert.equal(area.scrollTop, at, "the walk scrolled the reader");
  // What it found is directly under it, and the matches that were on screen moved down to make room.
  const note = page.el("search-older-note");
  assert.equal(note.hidden, false);
  assert.ok(Math.abs(note.getBoundingClientRect().top - chip.getBoundingClientRect().bottom) <= 1, "the note is not under the step back");
  assert.ok(rowWithId(page, all[25].id).getBoundingClientRect().top < rowWithId(page, all[40].id).getBoundingClientRect().top);
  assert.ok(rowWithId(page, all[40].id).getBoundingClientRect().top > below, "the older matches did not open under the step back");
});

test("`#262 search-load-older`: scrolling while a walk reads lets the step back go, and keeps the message the reader is on instead", async () => {
  for (const threads of [false, true]) await scrollingFromWalk(threads);
});

/** The test above, on a chat service without threads or with them: each draws an older page its own way. */
async function scrollingFromWalk(threads) {
  const { page, all } = await matchesOnScreen(threads);
  const area = page.el("scroll-area");
  const chip = page.el("load-older");
  area.scrollTop = Math.floor((chip.getBoundingClientRect().top + area.scrollTop) / 2);
  await area.dispatch("scroll");
  await page.settle();
  page.olderHold = searchHold();
  const hold = page.olderHold;
  void chip.click();
  await page.settle();
  assert.equal(chip.textContent, "Fetching older messages… · Stop");
  // The reader scrolls down the matches while the page is read: the step back goes off screen.
  area.scrollTop = 600;
  await area.dispatch("scroll");
  await page.settle();
  const reading = page.el("discord-log").children.find((li) => !li.hasClass("search-hidden") && li.getBoundingClientRect().bottom > 0);
  assert.ok(reading, "no row is on screen");
  const y = reading.getBoundingClientRect().top;
  hold.open();
  await settleWalk(page);
  assert.ok(matchedIds(page).includes(all[25].id), "the walk did not go on after the reader scrolled");
  assert.ok(Math.abs(reading.getBoundingClientRect().top - y) <= 1,
    `threads ${threads}: the message the reader was on moved from ${y}px to ${reading.getBoundingClientRect().top}px`);
  assert.ok(chip.getBoundingClientRect().bottom < 0, `threads ${threads}: the step back was brought back on screen`);
}

test("`#262 search-load-older`: Enter with the step back scrolled off screen brings it to the top of the list first", async () => {
  const { page, all } = await matchesOnScreen();
  const area = page.el("scroll-area");
  const chip = page.el("load-older");
  area.scrollTop = area.scrollHeight;
  await area.dispatch("scroll");
  await page.settle();
  assert.ok(chip.getBoundingClientRect().bottom < 0, "the step back is on screen, so this proves nothing");
  await press(page, page.el("search-field"), "Enter");
  assert.equal(area.scrollTop, 0, "Enter left the step back off screen");
  const top = chip.getBoundingClientRect().top;
  await settleWalk(page);
  assert.deepStrictEqual(matchedIds(page).slice(0, 3), [25, 30, 37].map((i) => all[i].id));
  assert.equal(chip.getBoundingClientRect().top, top, "the step back moved once it was brought into view");
  assert.equal(area.scrollTop, 0);
});

test("`#262 search-load-older`: the sentence over a list the search emptied is written once a walk, when it ends, and not per page", async () => {
  const { page, all } = await searchPage({ pages: 10 });
  await search(page, "engine");
  await page.settle();
  const sentence = page.el("search-empty");
  const before = sentence.textContent;
  assert.match(before, /^Searched 4 messages in this browser/);
  // Every write of the live region, from here on.
  let text = before;
  const writes = [];
  Object.defineProperty(sentence, "textContent", {
    configurable: true,
    get: () => text,
    set: (value) => { text = value; writes.push(value); },
  });
  const first = searchHold();
  page.olderHold = first;
  void page.el("load-older").click();
  await page.settle();
  // The first page lands, and the second is held: the walk is between pages.
  first.open();
  const second = searchHold();
  page.olderHold = second;
  for (let i = 0; i < 8; i += 1) await page.settle();
  assert.equal(searchReads(page).length, 2, "the walk is not on its second page");
  assert.equal(page.el("search-count").textContent, "0 of 8 loaded", "the count did not follow the page");
  assert.equal(sentence.textContent, before, "the sentence was rewritten while the walk read");
  assert.deepStrictEqual(writes, []);
  second.open();
  await settleWalk(page);
  assert.deepStrictEqual(writes,
    [`Searched 24 messages in this browser, a complete history back to ${searchMoment(page, all[16].timestamp)} (no gaps). None match.`],
    "the sentence was not written exactly once, when the walk ended");
});

test("`#262 search-load-older`: a walk in the other column ends this one, and reads only once this one's read is off the wire", async () => {
  const page = newPage();
  // No way to abort a request: the left column's read stays on the wire until it is answered.
  page.disableAbort();
  threadHistory(page, { top: 24 });
  await signIn(page);
  await showDiscord(page, page.messages);
  await twoColumns(page);
  await openerOf(cardRow(page, page.threads[0].id)).click();
  await page.settle();
  await search(page, "engine");
  await page.settle();
  const left = page.el("load-older");
  const right = page.el("side-older");
  assert.match(left.textContent, /^Search before /);
  assert.match(right.textContent, /^Search replies before /);
  const view = (path) => new URL(path, "http://fixture.test").searchParams.get("view");
  const hold = searchHold();
  page.olderHold = hold;
  void left.click();
  await page.settle();
  assert.equal(left.textContent, "Fetching older messages… · Stop");
  void right.click();
  for (let i = 0; i < 8; i += 1) await page.settle();
  assert.match(left.textContent, /^Search before /, "the left column's walk went on beside the right's");
  assert.equal(right.textContent, "Fetching older messages… · Stop");
  assert.deepStrictEqual(searchReads(page).map(view), ["main"], "the right column read while the left column's read was on the wire");
  hold.open();
  await settleWalk(page);
  const reads = searchReads(page).map(view);
  assert.equal(reads.filter((v) => v === "main").length, 1, "the ended walk read on");
  assert.equal(reads.filter((v) => v === "thread").length, SEARCH_OLDER_PAGES, "the right column's walk did not read once the left's was off the wire");
  assert.equal(page.el("search-older-note").hidden, true, "the ended walk said what it found");
});

test("`#262 search-load-older`: a reply's jump ends the walk, aborting its read, and goes on to the message it answers", async () => {
  for (const threads of [false, true]) {
    const page = newPage();
    const all = searchHistory(page, { pages: 10, threads,
      content: (i) => (i === 39 ? "engine answer" : i === 30 ? "engine question" : `message ${i}`) });
    all[39].reply_to = all[30].id;
    page.enableAbort();
    await signIn(page);
    await showDiscord(page, page.messages);
    await search(page, "engine");
    await page.settle();
    const hold = searchHold();
    page.olderHold = hold;
    void page.el("load-older").click();
    await page.settle();
    assert.equal(page.el("load-older").textContent, "Fetching older messages… · Stop");
    await tapArrow(page, rowWithId(page, all[39].id));
    assert.equal(page.olderOptions[0].signal.aborted, true, `threads ${threads}: the jump left the walk's read on the wire`);
    assert.doesNotMatch(page.el("load-older").textContent, /^Fetching/, `threads ${threads}: the walk went on under the jump`);
    // The step the walk had on the wire was the jump's first, and its abort no failure of the jump's.
    assert.equal(rowWithId(page, all[30].id).getAttribute("data-landed"), "true", `threads ${threads}: the jump did not arrive`);
    assert.match(statusText(page), /Here is the message it answers/);
    assert.equal(page.el("error").hidden, true, `threads ${threads}: the aborted read was reported as a failure`);
    assert.equal(page.el("search-older-note").hidden, true, `threads ${threads}: the ended walk said what it found`);
  }
});

test("`#262 search-load-older`: a filter's walk back to an old pin ends a walk in the other column", async () => {
  const page = newPage();
  threadHistory(page, { top: 24 });
  const [pin] = page.posts;
  page.pinned.set(pin.id, storedPin(pin));
  page.enableAbort();
  await signIn(page);
  await showDiscord(page, page.messages);
  await twoColumns(page);
  await openerOf(cardRow(page, page.threads[0].id)).click();
  await page.settle();
  // Every post matches, on the left; no reply does, on the right, whose step back offers the walk.
  await search(page, "post");
  await page.settle();
  assert.match(page.el("side-older").textContent, /^Search replies before /);
  // The old pin, selected over the left column's Pinned list.
  await togglePinned(page);
  await page.settle();
  await page.settle();
  await tapRow(page, pin.id, "pinned-log");
  // The right column's thread walks back for the search, its read on the wire.
  const hold = searchHold();
  page.olderHold = hold;
  void page.el("side-older").click();
  await page.settle();
  assert.equal(page.el("side-older").textContent, "Fetching older messages… · Stop");
  // Pinned off: the left column walks back to the pin, and one walk at a time is on the page.
  await togglePinned(page);
  await page.settle();
  assert.equal(page.olderOptions[0].signal.aborted, true, "the right column's read went on beside the walk back to the pin");
  assert.match(page.el("side-older").textContent, /^Search replies before /, "the right column's walk went on");
  hold.open();
  await settleWalk(page);
  assert.equal(page.el("side-search-older-note").hidden, true, "the ended walk said what it found");
  assert.ok(rowWithId(page, pin.id), "the walk back did not reach the pin");
});

test("`#262 search-load-older`: Main drawn from All reads its own newest page first, which is no older page and not counted as one", async () => {
  const page = newPage();
  pagedThreads(page, 4);
  await signIn(page);
  await showDiscord(page, page.messages);
  await pickThread(page, "main");
  const from = page.timelineCalls.length;
  await search(page, "engine");
  await page.settle();
  await page.el("load-older").click();
  await settleWalk(page);
  const reads = page.timelineCalls.slice(from).map((call) => [viewOf(call), beforeOf(call) !== null]);
  assert.deepStrictEqual(reads, [["main", false], ...Array(SEARCH_OLDER_PAGES).fill(["main", true])],
    "the walk did not read Main's newest page and then five older ones");
  assert.match(page.el("search-empty").textContent,
    /^Searched \d+ messages in this browser, a complete history back to .+ \(no gaps\)\. None match\. Main shows a thread when a reply held here matches; All may hold more replies\.$/);
});

/** A thread's id in `threadsHistory`. */
const historyThread = (t) => `spaces/A/threads/t${t}`;

/** Where `threadsHistory` has message `i` of `replies` replies a thread. */
const historyIndex = (t, r, replies = 6) => t * (replies + 1) + r;

/** The cards the filters let through, by thread id. */
const shownCards = (page) => page.el("side-cards").children.filter((li) => !li.hidden && !li.hasClass("search-hidden"))
  .map((li) => li.getAttribute("data-id"));

/** The older reads of All so far, as `[view, before]`. */
const allReads = (page) => page.pagesServed.map((path) => new URL(path, "http://fixture.test").searchParams)
  .filter((query) => query.get("view") === "flat").map((query) => query.get("before"));

/** The control at the head of the cards that searches their threads' older replies, or null. */
const repliesControl = (page) => page.el("side-search-replies");

/** Three replies saying "engine", each in its own thread, one, two and three pages behind All's newest. */
const ENGINE_REPLIES = new Set([historyIndex(5, 1), historyIndex(4, 3), historyIndex(3, 6)]);
const engineSaid = (t, r) => (ENGINE_REPLIES.has(historyIndex(t, r)) ? `the engine stalled again, ${t}.${r}` : `thread ${t} reply ${r}`);

test("`#262 search-load-older`: one column on All walks back to three older replies, and two columns find them too, from the cards' own walk", async () => {
  // One column, on All, as the owner had it: the walk back finds the three replies.
  const one = await repliesPage({ said: engineSaid }, false);
  await search(one.page, "engine");
  await one.page.settle();
  assert.deepStrictEqual(matchedIds(one.page), [], "the fixture already held a match");
  await one.page.el("load-older").click();
  await settleWalk(one.page);
  assert.deepStrictEqual(matchedIds(one.page), [...ENGINE_REPLIES].sort((a, b) => a - b).map((i) => one.all[i].id),
    "one column on All did not find the three older replies");

  // Two columns: Main on the left holds none of them, however far back it is walked.
  const { page, all } = await repliesPage({ said: engineSaid });
  await search(page, "engine");
  await page.settle();
  assert.deepStrictEqual(matchedIds(page), []);
  assert.match(page.el("search-empty").textContent, / Main shows a thread when a reply held here matches; All may hold more replies\.$/);
  assert.deepStrictEqual(shownCards(page), [], "a card was found before any older reply was read");
  assert.equal(page.el("side-list-state").textContent, "No threads match that search.");
  // The cards offer to search their threads' older replies, from where All reaches back to.
  const control = repliesControl(page);
  assert.ok(control && !control.hidden, "two columns offer no way to search the threads' older replies");
  const floor = all.length - 4;
  assert.equal(control.textContent, `Search replies before ${searchMoment(page, all[floor].timestamp)}`);
  assert.match(control.getAttribute("aria-label"),
    /^Search replies before .+: fetches up to 250 older messages of the whole channel, replies and all, from vibe-talk, and searches them here\.$/);
  await control.click();
  await settleWalk(page);
  // It read All's older pages from All's own cursor, and stopped at the end of the page bringing the third.
  assert.deepStrictEqual(allReads(page).filter((before) => before !== null),
    [floor, floor - 4, floor - 8].map((i) => all[i].id), "the walk did not read All back three pages from its cursor");
  assert.deepStrictEqual(shownCards(page).sort(), [3, 4, 5].map(historyThread), "the cards did not find the three threads");
  for (const t of [3, 4, 5]) assert.equal(replyHint(page, historyThread(t)), "in replies");
  const back = searchMoment(page, all[floor - 12].timestamp);
  assert.equal(page.el("side-replies-note").hidden, false);
  assert.equal(page.el("side-replies-note").textContent, `Found 3 threads in 12 older messages from vibe-talk, back to ${back}.`);
  assert.equal(control.textContent, `Search replies before ${back}`, "the control does not say how far back the next walk starts");
  assert.equal(page.el("side-list-state").hidden, true);
  assert.match(HTML_CODE, /<button id="side-search-replies" class="chip" type="button" hidden>/);
  assert.match(HTML_CODE, /<p id="side-replies-note" class="hint search-older-note" role="status" hidden><\/p>/);
  // A thumb's target, as the step back has; and Help says where it is.
  assert.match(cssBlock("#side-search-replies::after"), /content:\s*""/);
  assert.match(HTML_CODE, /the head of the\s+cards says <em>Search replies before Oct 3<\/em>/);
  // A found thread opens on the right with its matching reply shown and marked.
  await openerOf(cardRow(page, historyThread(3))).click();
  await page.settle();
  assert.deepStrictEqual(matchedIds(page, "side-log"), [all[historyIndex(3, 6)].id], "the found thread did not show its matching reply");
});

test("`#262 search-load-older`: the cards' walk reads at most five pages, and a second press walks on from where it stopped", async () => {
  const { page, all } = await repliesPage({ replies: 5 });
  await search(page, "engine");
  await page.settle();
  await repliesControl(page).click();
  await settleWalk(page);
  const older = () => allReads(page).filter((before) => before !== null);
  assert.equal(older().length, SEARCH_OLDER_PAGES, "the cards' walk was not bounded");
  const back = searchMoment(page, all[all.length - 4 - 20].timestamp);
  assert.equal(page.el("side-replies-note").textContent, `No more threads match in 20 older messages from vibe-talk, back to ${back}.`);
  await repliesControl(page).click();
  await settleWalk(page);
  assert.equal(older().length, SEARCH_OLDER_PAGES + 3, "the second press did not walk on to the start");
  assert.equal(page.el("side-replies-note").textContent, "Reached the start of this channel; no more threads match.");
  assert.equal(repliesControl(page).hidden, true, "the walk was offered past the start of the channel");
  assert.equal(page.el("side-list-state").textContent, "No threads match that search — all of this channel is loaded.");
  // Another word: the note goes with the search it spoke for, and the state still says how far back.
  await page.el("search-field").setValue("nothing like this");
  await page.settle();
  assert.equal(page.el("side-replies-note").hidden, true, "the last walk's note outlived its search");
  assert.equal(page.el("side-list-state").textContent, "No threads match that search — all of this channel is loaded.");
  assert.equal(repliesControl(page).hidden, true);
});

test("`#262 search-load-older`: the cards' walk at the start of the channel says what it found there", async () => {
  const { page } = await repliesPage({ threads: 3, replies: 2, said: (t, r) => (t === 0 && r === 1 ? "engine" : `reply ${t}.${r}`) });
  await search(page, "engine");
  await page.settle();
  await repliesControl(page).click();
  await settleWalk(page);
  assert.deepStrictEqual(shownCards(page), [historyThread(0)]);
  assert.equal(page.el("side-replies-note").textContent, "Reached the start of this channel. Found 1 thread.");
  assert.equal(repliesControl(page).hidden, true);
});

test("`#262 search-load-older`: the cards' walk starts no page its last page's time says would end past fifteen seconds", async () => {
  const { page, all } = await repliesPage({ said: (t, r) => (historyIndex(t, r) === historyIndex(4, 3) ? "engine" : `reply ${t}.${r}`) });
  page.olderTakes = 6000;
  await search(page, "engine");
  await page.settle();
  await repliesControl(page).click();
  await settleWalk(page);
  assert.equal(allReads(page).filter((before) => before !== null).length, 2, "a page that would end past the budget was started");
  assert.equal(page.el("side-replies-note").textContent,
    `Found 1 thread in 8 older messages from vibe-talk in 15 s, back to ${searchMoment(page, all[all.length - 12].timestamp)}.`);
});

test("`#262 search-load-older`: Stop aborts the cards' read on the wire, and a walk stopped with nothing found says so", async () => {
  const { page } = await repliesPage();
  await search(page, "engine");
  await page.settle();
  page.olderHold = searchHold();
  const hold = page.olderHold;
  void repliesControl(page).click();
  await page.settle();
  assert.equal(repliesControl(page).textContent, "Fetching older messages… · Stop");
  // A second tap at once is the same tap again.
  await repliesControl(page).click();
  await page.settle();
  assert.equal(page.olderOptions[0].signal.aborted, false, "a second tap in the walk's first moments stopped it");
  page.setClock(page.clock() + SEARCH_OLDER_TAP_MS);
  await repliesControl(page).click();
  await page.settle();
  assert.equal(page.olderOptions[0].signal.aborted, true, "Stop left the read on the wire");
  hold.open();
  await settleWalk(page);
  assert.equal(page.olderOptions.length, 1, "the walk read on after Stop");
  assert.equal(page.el("side-replies-note").hidden, false, "a walk stopped with nothing found said nothing");
  assert.equal(page.el("side-replies-note").textContent, "Stopped before any older messages arrived.");
  assert.equal(page.el("error").hidden, true, "Stop was reported as a failure");
  assert.match(repliesControl(page).textContent, /^Search replies before /);
});

test("`#262 search-load-older`: a change to the search, a thread opened on the right, or leaving two columns ends the cards' walk where it is", async () => {
  for (const end of ["typed", "thread", "narrow", "closed"]) {
    const { page } = await repliesPage();
    await search(page, "engine");
    await page.settle();
    page.olderHold = searchHold();
    const hold = page.olderHold;
    void repliesControl(page).click();
    await page.settle();
    if (end === "typed") await page.el("search-field").setValue("engine room");
    else if (end === "thread") await openerOf(cardRow(page, historyThread(5))).click();
    else if (end === "narrow") await page.setDesk(false);
    else await page.el("search-toggle").click();
    await page.settle();
    assert.equal(page.olderOptions[0].signal.aborted, true, `${end}: the cards' read on the wire went on`);
    hold.open();
    await settleWalk(page);
    assert.equal(page.olderOptions.length, 1, `${end}: the walk read on`);
    assert.equal(page.el("side-replies-note").hidden, true, `${end}: the ended walk wrote its note`);
    assert.equal(page.el("error").hidden, true, `${end}: the ended walk was reported as a failure`);
  }
});

test("`#262 search-load-older`: one walk at a time: Main's walk ends the cards', and the cards' ends Main's", async () => {
  const { page } = await repliesPage({ threads: 40 });
  await search(page, "engine");
  await page.settle();
  // The cards' walk, then Main's: the cards' read is aborted, and Main's waits for it to be off the wire.
  page.olderHold = searchHold();
  let hold = page.olderHold;
  void repliesControl(page).click();
  await page.settle();
  void page.el("load-older").click();
  await page.settle();
  assert.equal(page.olderOptions[0].signal.aborted, true, "Main's walk left the cards' read on the wire");
  hold.open();
  await settleWalk(page);
  assert.match(repliesControl(page).textContent, /^Search replies before /);
  const reads = page.pagesServed.map((path) => new URL(path, "http://fixture.test").searchParams)
    .filter((query) => query.get("before") !== null).map((query) => query.get("view"));
  assert.equal(reads[0], "flat");
  assert.ok(reads.slice(1).length > 0 && reads.slice(1).every((view) => view === "main"), `Main's walk did not read Main: ${reads}`);
  // Main's walk, then the cards': Main's read is aborted.
  page.olderHold = searchHold();
  hold = page.olderHold;
  const from = page.olderOptions.length;
  void page.el("load-older").click();
  await page.settle();
  void repliesControl(page).click();
  await page.settle();
  assert.equal(page.olderOptions[from].signal.aborted, true, "the cards' walk left Main's read on the wire");
  hold.open();
  await settleWalk(page);
  assert.equal(page.el("search-older-note").hidden, true, "Main's ended walk wrote its note");
  assert.ok(page.el("side-replies-note").textContent !== "", "the cards' walk did not run once Main's had ended");
});

test("`#262 search-load-older`: over the thread list on a phone, Enter in the search field walks the cards' replies, not Main behind them", async () => {
  const { page, all } = await repliesPage({ said: engineSaid }, false);
  await pickThread(page, "threads");
  assert.equal(page.el("screen-main").getAttribute("data-columns"), "list");
  await search(page, "engine");
  await page.settle();
  assert.match(repliesControl(page).textContent, /^Search replies before /);
  const from = page.pagesServed.length;
  await press(page, page.el("search-field"), "Enter");
  await settleWalk(page);
  const views = page.pagesServed.slice(from).map((path) => new URL(path, "http://fixture.test").searchParams)
    .filter((query) => query.get("before") !== null).map((query) => query.get("view"));
  assert.deepStrictEqual(views, ["flat", "flat", "flat"], "Enter over the thread list did not walk All's replies");
  assert.deepStrictEqual(shownCards(page).sort(), [3, 4, 5].map(historyThread));
  assert.match(page.el("side-replies-note").textContent, /^Found 3 threads in 12 older messages from vibe-talk, back to /);
  assert.equal(page.el("search-older-note").hidden, true, "Main, behind the list, was walked");
  void all;
});

test("`#262 search-load-older`: in two columns Enter walks the cards' replies when the keys are in them, or when Main has nothing older", async () => {
  const { page } = await repliesPage({ said: engineSaid });
  await search(page, "engine");
  await page.settle();
  // The keys in the left column, which offers its own walk: Enter walks Main, as before.
  let from = page.pagesServed.length;
  await press(page, page.el("search-field"), "Enter");
  await settleWalk(page);
  const views = () => page.pagesServed.slice(from).map((path) => new URL(path, "http://fixture.test").searchParams)
    .filter((query) => query.get("before") !== null).map((query) => query.get("view"));
  assert.ok(views().length > 0 && views().every((view) => view === "main"), `Enter with the keys in Main did not walk Main: ${views()}`);
  // Main is all loaded now: Enter walks the cards'.
  assert.equal(page.el("load-older").hidden, true, "Main still has older messages, so this proves nothing");
  from = page.pagesServed.length;
  await press(page, page.el("search-field"), "Enter");
  await settleWalk(page);
  assert.deepStrictEqual(views(), ["flat", "flat", "flat"], "Enter did not walk the cards' replies once Main had nothing older");
  assert.deepStrictEqual(shownCards(page).sort(), [3, 4, 5].map(historyThread));
});

test("`#262 search-load-older`: with All never read, the cards' walk reads All's newest page first, which is not counted as one of the five", async () => {
  const store = new Map([["vibe-talk.voice.columns", "two"]]);
  const page = newPage(store);
  threadsHistory(page, { said: engineSaid });
  page.wideDesk = true;
  page.enableAbort();
  await signIn(page);
  await showDiscord(page, page.messages);
  assert.ok(inTwoColumns(page), "the page did not open in two columns");
  // Every read of All so far is the counts' newest page, if any, which gave no cursor to walk back on.
  await search(page, "engine");
  await page.settle();
  const from = page.pagesServed.length;
  await repliesControl(page).click();
  await settleWalk(page);
  const reads = page.pagesServed.slice(from).map((path) => new URL(path, "http://fixture.test").searchParams)
    .filter((query) => query.get("view") === "flat").map((query) => query.get("before") !== null);
  assert.deepStrictEqual(reads, [false, true, true, true], "the walk did not read All's newest page and then three older ones");
  assert.match(page.el("side-replies-note").textContent, /^Found 3 threads in 12 older messages from vibe-talk, back to /);
});

test("`#262 search-load-older`: a thread arriving live mid-walk whose first message matches is shown, but not counted as found by the cards' walk", async () => {
  const { page, all } = await repliesPage({ said: engineSaid });
  const stream = page.stream();
  await search(page, "engine");
  await page.settle();
  page.olderHold = searchHold();
  const hold = page.olderHold;
  void repliesControl(page).click();
  await page.settle();
  const floor = all.length - 4;
  // A new thread, its first message saying the word, on the server and then on the stream, which re-reads Main.
  const live = "spaces/A/threads/live";
  const root = message({ id: "8900000000000099999", content: "the engine is back",
    timestamp: new Date(Date.UTC(2026, 7, 19, 13, 0, 0)).toISOString(),
    thread: { id: live, root_message_id: "8900000000000099999", is_root: true, reply_count: 2, reply_count_exact: true } });
  all.push(root);
  await deliver(page, stream, sseMessage(root));
  await page.settle();
  assert.ok(shownCards(page).includes(live), "the live thread's card is not shown");
  hold.open();
  await settleWalk(page);
  // Three pages, as without it: the live card neither ended the walk at two nor is in the count.
  assert.deepStrictEqual(allReads(page).filter((before) => before !== null), [floor, floor - 4, floor - 8].map((i) => all[i].id),
    "a live match ended the cards' walk early");
  assert.equal(page.el("side-replies-note").textContent,
    `Found 3 threads in 12 older messages from vibe-talk, back to ${searchMoment(page, all[floor - 12].timestamp)}.`);
});

test("`#262 search-load-older`: a matching reply whose thread has no card is said, not passed over in \"Nothing more\"", async () => {
  const page = newPage();
  const all = threadsHistory(page, { threads: 10, replies: 3 });
  // Thread 0 is not in the list of threads, and its first message is older than any page the walk reads; one
  // reply to it, much later, says the word, two pages behind All's newest.
  const t0 = historyThread(0);
  page.threads.splice(page.threads.findIndex((summary) => summary.id === t0), 1);
  const reply = message({ id: "8900000000000099998", content: "the engine stalled in the old thread",
    timestamp: new Date((Date.parse(all[29].timestamp) + Date.parse(all[30].timestamp)) / 2).toISOString(),
    thread: { ...all[1].thread } });
  all.splice(30, 0, reply);
  page.enableAbort();
  await signIn(page);
  await showDiscord(page, page.messages);
  await twoColumns(page);
  await search(page, "engine");
  await page.settle();
  assert.ok(!cardRow(page, t0), "thread 0 has a card, so this proves nothing");
  await repliesControl(page).click();
  await settleWalk(page);
  assert.equal(allReads(page).filter((before) => before !== null).length, SEARCH_OLDER_PAGES);
  assert.ok(page.messages.includes(reply) && allReads(page).includes(all[33].id), "the walk did not read past the reply");
  assert.deepStrictEqual(shownCards(page), []);
  assert.equal(page.el("side-replies-note").textContent,
    `No more threads match in 20 older messages from vibe-talk, back to ${searchMoment(page, all[17].timestamp)}. ` +
    "1 more thread with a matching reply is not among the threads loaded.");
});

test("`#262 search-load-older`: a page of the cards' walk that fails ends it, said where every failed read is and on the status line", async () => {
  const { page } = await repliesPage({ threads: 12 });
  await search(page, "engine");
  await page.settle();
  const serve = page.timeline;
  let reads = 0;
  page.timeline = async (path, options) => {
    if (/[?&]before=/.test(String(path)) && ++reads === 2) return json(502, { error: "chat_error", detail: "the provider returned HTTP 502" });
    return serve(path, options);
  };
  await repliesControl(page).click();
  await settleWalk(page);
  assert.equal(reads, 2, "the walk read on after a page failed");
  assert.equal(page.el("error").hidden, false, "the failed page was not reported");
  assert.equal(page.el("status").textContent, "Could not search further back — try again.");
  assert.match(repliesControl(page).textContent, /^Search replies before /);
  // `#578 search-status-clarity`. And under the control, with the reason.
  assert.match(page.el("side-replies-note").textContent, new RegExp("^vibe-talk could not get older messages: " +
    "the provider returned HTTP 502\\. Before that, 4 older messages from vibe-talk, back to .+\\. " +
    "Press the button again to retry\\.$"));
});

test("`#262 search-load-older`: Main's walk stopped with nothing more found says so, rather than nothing", async () => {
  const { page, all } = await searchPage({ pages: 10, content: (i) => (i === 38 ? "engine" : `message ${i}`) });
  page.enableAbort();
  await search(page, "engine");
  await page.settle();
  assert.deepStrictEqual(matchedIds(page), [all[38].id]);
  // The walk's second page is held until it is stopped.
  const serve = page.channelPage;
  const hold = searchHold();
  let reads = 0;
  page.channelPage = async (path, options) => {
    if (/[?&]before=/.test(String(path)) && ++reads === 2) {
      await new Promise((resolve, reject) => {
        hold.promise.then(resolve);
        options.signal.addEventListener("abort", () => reject(Object.assign(new Error("aborted"), { name: "AbortError" })));
      });
    }
    return serve(path, options);
  };
  void page.el("load-older").click();
  await page.settle();
  assert.equal(page.el("load-older").textContent, "Fetching… 4 older messages · Stop");
  page.setClock(page.clock() + SEARCH_OLDER_TAP_MS);
  await page.el("load-older").click();
  hold.open();
  await settleWalk(page);
  assert.equal(reads, 2);
  assert.equal(page.el("search-older-note").hidden, false, "a walk stopped with nothing found said nothing");
  assert.equal(page.el("search-older-note").textContent,
    `Stopped. None of the 4 older messages from vibe-talk, back to ${searchMoment(page, all[32].timestamp)}, match.`);
  // Stopped before any page landed, it says that.
  const second = await searchPage({ pages: 10, content: (i) => (i === 38 ? "engine" : `message ${i}`) });
  second.page.enableAbort();
  await search(second.page, "engine");
  await second.page.settle();
  second.page.olderHold = searchHold();
  void second.page.el("load-older").click();
  await second.page.settle();
  second.page.setClock(second.page.clock() + SEARCH_OLDER_TAP_MS);
  await second.page.el("load-older").click();
  await settleWalk(second.page);
  assert.equal(second.page.el("search-older-note").textContent, "Stopped before any older messages arrived.");
});

// --- `#578 search-status-clarity` --------------------------------------------------------------------
//
// The owner, 2026-10-27: "nothing in the search loading view makes sense ... it shows me no hits and a
// button 'Search before October 25'. I press it and it does nothing for a while and then shows THE SAME
// button." A press over a busy channel brought fifty more messages of the same day, the control named the
// day alone, and a walk that found nothing over a list the search had emptied said nothing at all. And
// "Nothing in the 82 messages loaded so far" did not say whether those were a dense history or a sparse
// set, nor "Searching… 1 of 5" one of five what.

test("`#578 search-status-clarity`: every press that brings older messages of the same day moves the control, to the minute", async () => {
  for (const threads of [false, true]) {
    // Forty messages a minute apart: every one of them on the same day.
    const { page, all } = await searchPage({ pages: 10, spacing: 60000, threads });
    await search(page, "engine");
    await page.settle();
    const chip = page.el("load-older");
    const at = (i) => searchMoment(page, all[i].timestamp);
    assert.equal(searchDay(page, all[0].timestamp), searchDay(page, all[39].timestamp), "the premise: one day");
    assert.equal(chip.textContent, `Search before ${at(36)}`);
    await chip.click();
    await settleWalk(page);
    assert.equal(chip.textContent, `Search before ${at(16)}`, `threads ${threads}: the press did not move the control`);
    assert.equal(page.el("search-older-note").textContent,
      `None of the 20 older messages from vibe-talk, back to ${at(16)}, match.`);
    assert.equal(page.el("search-empty").textContent,
      `Searched 24 messages in this browser, a complete history back to ${at(16)} (no gaps). None match.`);
    // The next press goes on from there, to the start.
    await chip.click();
    await settleWalk(page);
    assert.equal(chip.hidden, true);
    assert.match(page.el("search-older-note").textContent, /^Reached the start of /);
  }
});

test("`#578 search-status-clarity`: a step back that brings nothing older says so, and the next press walks on", async () => {
  for (const threads of [false, true]) {
    const { page, all } = await searchPage({ pages: 10, threads });
    // The server's walk below a page it served from its cache found nothing older yet: an empty page, a
    // cursor to go on from. Five of those, then the history as it is.
    const route = threads ? "timeline" : "channelPage";
    const serve = page[route];
    let empty = SEARCH_OLDER_PAGES;
    page[route] = async (path, options) => {
      const before = /[?&]before=([^&]+)/.exec(String(path));
      if (!before || empty === 0) return serve(path, options);
      empty -= 1;
      page.pagesServed.push(String(path));
      const cursor = decodeURIComponent(before[1]);
      return threads
        ? json(200, timelineAnswer({ view: "flat", messages: [], has_more: true, next_before: cursor }))
        : json(200, { channel: CHANNEL, messages: [], returned: 0, limit: 4, has_more: true, next_before: cursor, dismissed: [] });
    };
    await search(page, "engine");
    await page.settle();
    const chip = page.el("load-older");
    const before = chip.textContent;
    await chip.click();
    await settleWalk(page);
    assert.equal(page.el("search-older-note").textContent,
      "Discord sent nothing older this time, though it says older messages exist. Press the button again to keep going.",
      `threads ${threads}: a press that brought nothing said nothing`);
    assert.equal(chip.textContent, before, `threads ${threads}: the control moved over nothing`);
    assert.equal(page.el("search-empty").textContent,
      `Searched 4 messages in this browser, a complete history back to ${searchMoment(page, all[36].timestamp)} (no gaps). None match.`,
      `threads ${threads}: an empty step back moved the stretch`);
    await chip.click();
    await settleWalk(page);
    assert.equal(chip.textContent, `Search before ${searchMoment(page, all[16].timestamp)}`, `threads ${threads}: the next press stood still`);
  }
});

test("`#578 search-status-clarity`: a newest read that reaches none of what is loaded leaves it scattered below, and says how much", async () => {
  for (const threads of [false, true]) {
    const { page, all } = await searchPage({ pages: 10, threads });
    await search(page, "engine");
    await page.settle();
    await page.el("load-older").click();
    await settleWalk(page);
    // Six arrive while the page is away, more than a read holds: its next newest read is the newest four.
    const later = Date.parse(all[all.length - 1].timestamp);
    for (let i = 1; i <= 6; i += 1) {
      all.push(message({ id: String(8700000000000000100n + BigInt(i)), content: `later ${i}`,
        timestamp: new Date(later + i * 60000).toISOString() }));
    }
    await reReadChannel(page);
    await page.settle();
    assert.equal(page.el("search-empty").textContent,
      `Searched 4 messages in this browser, a complete history back to ${searchMoment(page, all[all.length - 4].timestamp)} ` +
      "(no gaps), plus 24 scattered older ones. None match.", `threads ${threads}: the gap was not said`);
  }
});

test("`#578 search-status-clarity`: All says its top-level messages and, of their threads, how many it holds every reply of", async () => {
  // Four threads of one reply each; All's newest page holds three of them whole, and older history.
  const page = newPage();
  const all = threadsHistory(page, { threads: 4, replies: 1, size: 6 });
  await signIn(page);
  await showDiscord(page, page.messages);
  await search(page, "engine");
  await page.settle();
  assert.equal(page.el("search-empty").textContent,
    `Searched 6 messages in this browser: every top-level message back to ${searchMoment(page, all[2].timestamp)} (no gaps), ` +
    "and every reply in their 3 threads. None match.");
  // Bounded, as Slack's is: a page leaving out one thread's replies. All reaches the start, but is not whole.
  const bounded = newPage();
  const held = threadsHistory(bounded, { threads: 3, replies: 2, size: 50 });
  allLeavingOut(bounded, [historyThread(1)]);
  await signIn(bounded);
  await showDiscord(bounded, bounded.messages);
  assert.equal(channelSummaryText(bounded), "lead team — back to the first message; 1 thread here has replies not loaded");
  assert.equal(bounded.el("timeline-notice").textContent,
    "1 thread here has replies All has not loaded; open a thread to read all of it.");
  await search(bounded, "engine");
  await bounded.settle();
  assert.equal(bounded.el("search-empty").textContent,
    `Searched 7 messages in this browser: every top-level message back to the first one (${searchMoment(bounded, held[0].timestamp)}), ` +
    "and every reply in 2 of their 3 threads. None match.");
});

test("`#603 server-side-search`: All's notice of threads longer than it brings is read as its bound, and said in threads", async () => {
  // The server reads every thread on All's page now, and names only threads past fifty replies.
  const notice = "Some threads' replies are not in All: 1 thread here has more than 50 replies, and All brings " +
    "the newest 50 of each; open a thread to read all of it.";
  const bounded = newPage();
  threadsHistory(bounded, { threads: 3, replies: 2, size: 50 });
  allLeavingOut(bounded, [historyThread(1)], notice);
  await signIn(bounded);
  await showDiscord(bounded, bounded.messages);
  assert.equal(channelSummaryText(bounded), "lead team — back to the first message; 1 thread here has replies not loaded");
  assert.equal(bounded.el("timeline-notice").textContent,
    "1 thread here has replies All has not loaded; open a thread to read all of it.");
});

test("`#578 search-status-clarity`: rows saved on this device claim no stretch until a read checks them", async () => {
  const first = newPage();
  const all = searchHistory(first, { threads: true, pages: 3 });
  await signIn(first);
  await showDiscord(first, first.messages);
  let timeline = null;
  const page = reloadPage(first.storage, (p) => {
    searchHistory(p, { threads: true, pages: 3 });
    timeline = gate(p.timeline);
    p.timeline = timeline.respond;
  });
  await page.settle();
  await search(page, "engine");
  await page.settle();
  const back = searchMoment(page, all[8].timestamp);
  assert.equal(page.el("search-empty").textContent,
    `Searched 4 messages saved on this device, back to ${back}, not yet checked for gaps. None match.`);
  timeline.open();
  await page.settle();
  await page.settle();
  assert.equal(page.el("search-empty").textContent,
    `Searched 4 messages in this browser, a complete history back to ${back} (no gaps). None match.`,
    "a read that joined what was saved did not vouch for it");
});

test("`#578 search-status-clarity`: without threads a gap is saved with the rows, and a reload still says what is scattered", async () => {
  const later = (all) => {
    const from = Date.parse(all[39].timestamp);
    for (let i = 1; i <= 6; i += 1) {
      all.push(message({ id: String(8700000000000000100n + BigInt(i)), content: `later ${i}`,
        timestamp: new Date(from + i * 60000).toISOString() }));
    }
  };
  const { page, all } = await searchPage({ pages: 10 });
  await search(page, "engine");
  await page.settle();
  await page.el("load-older").click();
  await settleWalk(page);
  later(all);
  await reReadChannel(page);
  await page.settle();
  const said = `Searched 4 messages in this browser, a complete history back to ${searchMoment(page, all[all.length - 4].timestamp)} ` +
    "(no gaps), plus 24 scattered older ones. None match.";
  assert.equal(page.el("search-empty").textContent, said);
  let reads = null;
  const reloaded = reloadPage(page.storage, (p) => {
    later(searchHistory(p, { pages: 10 }));
    reads = gate(p.channelPage);
    p.channelPage = reads.respond;
  });
  await reloaded.settle();
  await search(reloaded, "engine");
  await reloaded.settle();
  assert.match(reloaded.el("search-empty").textContent, /^Searched 28 messages saved on this device, back to .+, not yet checked for gaps\. None match\.$/,
    "rows drawn from the device claimed a stretch before any read");
  reads.open();
  await reloaded.settle();
  await reloaded.settle();
  assert.equal(reloaded.el("search-empty").textContent, said, "the reload forgot the gap");
});

test("`#578 search-status-clarity`: only the notice that All left replies out is said in threads; a forum's own stays as it came", async () => {
  const page = newPage();
  threadsHistory(page, { threads: 3, replies: 2, size: 50 });
  const forum = "This channel contains threads.";
  allLeavingOut(page, [], forum);
  await signIn(page);
  await showDiscord(page, page.messages);
  assert.equal(page.el("timeline-notice").textContent, forum);
  assert.equal(page.el("timeline-notice").hidden, false);
});

// --- `#606 server-side-search`: the search follows the view ----------------------------------------
//
// The owner, 2026-10-27: in Main a thread stands for all its children, so any hit in the thread keeps
// it; in All threads are unpacked inline and every message is a candidate on its own; over the cards a
// thread with any hit is chosen, and unpacking it shows only the hits, with folded lines between them.

test("`#606 server-side-search`: in All every message is a candidate on its own, by the shared language", async () => {
  const page = await threadPage("flat");
  await search(page, "in:thread");
  await page.settle();
  assert.deepStrictEqual(matchedIds(page), ["202", "204"], "in:thread is the replies, and nothing else");
  await page.el("search-field").setValue("root OR announcement");
  await page.settle();
  assert.deepStrictEqual(matchedIds(page), ["200", "201", "203"]);
  await page.el("search-field").setValue("thread -answer");
  await page.settle();
  assert.deepStrictEqual(matchedIds(page), ["201", "203"], "a minus takes the replies out");
  await page.el("search-field").setValue("\"FIRST thread\"");
  await page.settle();
  assert.deepStrictEqual(matchedIds(page), ["201", "202"], "a phrase, whatever its case");
  // NEGATIVE CONTROL: a word nothing says matches nothing.
  await page.el("search-field").setValue("kestrel");
  await page.settle();
  assert.deepStrictEqual(matchedIds(page), []);
});

test("`#606 server-side-search`: in Main a thread stands for its children, so a hit in any reply keeps its root", async () => {
  const page = await threadPage("main");
  await search(page, "in:thread");
  await page.settle();
  assert.deepStrictEqual(matchedIds(page), ["201", "203"], "the roots of the threads whose replies match");
  await page.el("search-field").setValue("second answer");
  await page.settle();
  assert.deepStrictEqual(matchedIds(page), ["203"], "only the thread whose reply says both words");
  await page.el("search-field").setValue("announcement");
  await page.settle();
  assert.deepStrictEqual(matchedIds(page), ["200"], "a message of Main's own matches as itself");
  // NEGATIVE CONTROL: a reply holding one word and its root the other is no message holding both.
  await page.el("search-field").setValue("root answer");
  await page.settle();
  assert.deepStrictEqual(matchedIds(page), [], "the thread's words were matched together, not message by message");
});

test("`#606 server-side-search`: over the cards a thread with any hit is chosen, and unpacked it shows only its hits, with lines that open the rest", async () => {
  const { page } = await unpackPage();
  await page.el("side-unpack").click();
  await page.settle();
  const cards = () => page.el("side-cards").children.filter((li) => li.hasAttribute("data-card") &&
    !li.hidden && !li.hasClass("search-hidden")).map((li) => li.getAttribute("data-id"));
  const shownRows = (threadId) => unpackRows(page, threadId)
    .filter((li) => !li.hidden && !li.hasClass("search-hidden"))
    .flatMap((li) => (li.getAttribute("data-ids") || "").split(" "));
  const line = (li, below) => {
    const seam = below ? li.seamBelowLine : li.seamLine;
    return seam && seam.parentNode === li ? seam.textContent : null;
  };
  await search(page, "read two");
  await page.settle();
  assert.deepStrictEqual(cards(), ["spaces/A/threads/sum", "spaces/A/threads/raw"], "a reply's hit did not choose its card");
  assert.deepStrictEqual(shownRows("spaces/A/threads/sum"), ["702"]);
  assert.deepStrictEqual(shownRows("spaces/A/threads/raw"), ["706"]);
  const sumCard = page.el("side-cards").children.find((li) => li.getAttribute("data-id") === "spaces/A/threads/sum");
  const hit = unpackRows(page, "spaces/A/threads/sum").find((li) => (li.getAttribute("data-ids") || "").split(" ").includes("702"));
  assert.equal(line(sumCard, true), "… 2 unmatched messages …", "no line for the run before the first hit");
  assert.equal(line(hit, true), "… 1 unmatched message …", "no line for the run after the last hit");
  // A tap on the card's line opens the run it stands for, and only that run.
  await sumCard.seamBelowLine.click();
  await page.settle();
  assert.deepStrictEqual(shownRows("spaces/A/threads/sum"), ["700", "701", "702"]);
  assert.equal(line(sumCard, true), null, "the opened run kept its line");
  // A word only one thread's card says chooses that card alone; NEGATIVE CONTROL for the reply rule.
  await page.el("search-field").setValue("jog memory");
  await page.settle();
  assert.deepStrictEqual(cards(), ["spaces/A/threads/sum"]);
  // The search closed: every block whole again, and no line left behind.
  await page.el("search-toggle").click();
  await page.settle();
  assert.deepStrictEqual(shownRows("spaces/A/threads/sum"), ["700", "701", "702", "703"]);
  // Closing the search draws the cards again: every card and row as it now stands.
  for (const li of page.el("side-cards").children) {
    assert.equal(line(li, true), null, `a line was left below ${li.getAttribute("data-id")}`);
    assert.equal(line(li, false), null, `a line was left above ${li.getAttribute("data-id")}`);
  }
});

test("`#606 server-side-search`: the cards' line for the threads after a card and its block's line for the run before its hit each keep their own place", async () => {
  const { page } = await unpackPage();
  await page.el("side-unpack").click();
  await page.settle();
  const line = (li, below) => {
    const seam = below ? li.seamBelowLine : li.seamLine;
    return seam && seam.parentNode === li ? seam.textContent : null;
  };
  const byId = (id) => page.el("side-cards").children.find((li) => li.getAttribute("data-id") === id ||
    (li.getAttribute("data-ids") || "").split(" ").includes(id));
  // Only the summed thread's second read reply says it: the raw thread after it is hidden.
  await search(page, "sum read two");
  await page.settle();
  for (let pass = 0; pass < 2; pass += 1) {
    assert.equal(line(byId("spaces/A/threads/sum"), true), "… 4 unmatched messages in 1 thread …",
      `pass ${pass}: the cards' line below the card was taken`);
    assert.equal(line(byId("702"), false), "… 2 unmatched messages …", `pass ${pass}: the block's run before its hit has no line`);
    assert.equal(line(byId("702"), true), "… 1 unmatched message …");
    // Another pass of the search draws the same lines, not the other's.
    await page.el("search-field").setValue("sum read two ");
    await page.settle();
  }
});

// --- `#605`, `#607`, `#608 server-side-search`: the server's copy, searched --------------------------

const SERVER_SEARCH_DELAY_MS = sourceConstant("SERVER_SEARCH_DELAY_MS");
const SEARCH_FURTHER_POLL_MS = sourceConstant("SEARCH_FURTHER_POLL_MS");

/** A channel with two threads, open in `view`, on a server that keeps a copy (or none, with `cache` false). */
async function serverSearchPage(view = "flat", cache = true) {
  const page = newPage();
  if (cache) page.messageCache = messageCacheStatus();
  const data = threadData();
  page.threadingSupported = true;
  page.threads = data.threads;
  await signIn(page);
  await showDiscord(page, data.messages);
  await pickThread(page, view);
  return page;
}

/** Type `query`, and let the typing pause long enough for the server to be asked and to answer. */
async function searchServer(page, query) {
  await search(page, query);
  await page.settle();
  page.expireTimers(SERVER_SEARCH_DELAY_MS);
  await page.settle();
}

/** Tap the server's one line open (`#1762`): the snippets are drawn only now. */
async function expandServer(page) {
  await page.el("server-line").click();
  await page.settle();
}

/** One channel's part of a search answer: searched, back to `back`, with these facts. */
const searchedScope = (fields = {}) => ({
  channel: CHANNEL, state: "searched", examined: 120, searched_back_to_ms: Date.parse("2026-08-01T12:00:00Z"),
  held_from_ms: Date.parse("2026-08-01T12:00:00Z"), top_level_only: true, whole: false, expanding: true,
  capped: 0, partial: 0, withheld: 0, stale: 0, ...fields,
});

const searchAnswer = (hits, scopes, extra = {}) =>
  json(200, { hits, scopes, upstream: "none", untrusted_content_notice: "third-party text", ...extra });

test("`#605 server-side-search`: a pause in the typing searches the server's copy below what is loaded, and the line says what was searched", async () => {
  const page = await serverSearchPage();
  const old = message({ id: "150", content: "an old kestrel by the weir", timestamp: "2026-08-02T09:00:00Z" });
  page.serverSearch = async () => searchAnswer([old], [searchedScope()]);
  await search(page, "kestrel");
  await page.settle();
  assert.equal(page.serverSearchCalls.length, 0, "the server was asked before the typing paused");
  page.expireTimers(SERVER_SEARCH_DELAY_MS);
  await page.settle();
  assert.equal(page.serverSearchCalls.length, 1);
  const asked = new URL(page.serverSearchCalls[0], "http://fixture.test");
  assert.equal(asked.pathname, `/api/v1/channels/${CHANNEL.id}/search`);
  assert.equal(asked.searchParams.get("q"), "kestrel");
  assert.ok(Number(asked.searchParams.get("below")) > 0, "not only what lies below the loaded messages");
  assert.equal(page.el("server-search").hidden, false);
  // `#1762`: the answer alone draws nothing but the one line at the foot.
  // `#1786`: the hit stands in the timeline as a card; the foot only opens details.
  assert.equal(page.el("server-line").textContent, "Server search details");
  assert.equal(page.el("server-detail").hidden, true);
  // `#1813`: while the section stands at the foot, the status pill waits rather
  // than cover the collapsed line's label (the wait `#1786` gave its details).
  assert.match(cssBlock("#frame-body[data-server-search] #status-line"), /visibility:\s*hidden/,
    "the status pill still covers the Search the server line");
  assert.deepStrictEqual(page.el("server-hits").children, [], "a snippet was drawn at the foot");
  const placed = page.el("discord-log").children.filter((li) => li.getAttribute("data-server-hit"));
  assert.deepStrictEqual(placed.map((li) => li.getAttribute("data-id")), ["150"], "the in-scope hit is not a card in the timeline");
  assert.equal(placed[0].getAttribute("data-server-hit"), "card");
  await expandServer(page);
  assert.match(page.el("search-scope").textContent,
    /^No upstream search · this page: back to .+ · server: back to .+ \(still expanding\) · 125 messages searched$/);
  // The same search again asks nothing; a change of search asks again.
  await page.el("search-field").setValue("KESTREL");
  await page.settle();
  page.expireTimers(SERVER_SEARCH_DELAY_MS);
  await page.settle();
  assert.equal(page.serverSearchCalls.length, 1, "the same search was asked twice");
  // `#3364`: a trailing space isn't the same search any more — it asks for a
  // word boundary, the tree carries it, and the server has to be asked again
  // with the space encoded in the query.
  await page.el("search-field").setValue("kestrel ");
  await page.settle();
  page.expireTimers(SERVER_SEARCH_DELAY_MS);
  await page.settle();
  assert.equal(page.serverSearchCalls.length, 2, "an edge space reused the unbounded answer");
  assert.equal(new URL(page.serverSearchCalls[1], "http://fixture.test").searchParams.get("q"), "kestrel ");
  // Closed, the section goes, and nothing more is asked.
  await page.el("search-toggle").click();
  await page.settle();
  assert.equal(page.el("server-search").hidden, true);
});

test("`#605 server-side-search`: the line says why the server did not search, and a page with no copy on the server asks nothing", async () => {
  const page = await serverSearchPage();
  page.serverSearch = async () => searchAnswer([], [{ ...searchedScope(), state: "not_searched", reason: "read_scope",
    examined: 0, searched_back_to_ms: undefined, held_from_ms: undefined }]);
  await searchServer(page, "kestrel");
  await expandServer(page);
  assert.match(page.el("search-scope").textContent, / · server: not searched \(this device holds the read-only token\) · /);
  page.serverSearch = async () => json(502, { error: "chat_error", detail: "the server is restarting" });
  await searchServer(page, "heron");
  assert.equal(page.el("server-line").textContent, "The server could not be searched — tap for details");
  await expandServer(page);
  assert.match(page.el("search-scope").textContent, / · server: could not be searched \(the server is restarting\) · /);
  // NEGATIVE CONTROL: no copy kept, nothing asked, and the line says so.
  const bare = await serverSearchPage("flat", false);
  await searchServer(bare, "kestrel");
  assert.equal(bare.serverSearchCalls.length, 0);
  await expandServer(bare);
  assert.match(bare.el("search-scope").textContent, / · server: keeps no copy · /);
});

test("`#607 server-side-search`: hits the page already holds are not repeated, and All channels searches every channel", async () => {
  const page = await serverSearchPage();
  const held = page.messages.find((m) => m.id === "202");
  const elsewhere = { ...message({ id: "990", content: "a kestrel elsewhere", timestamp: "2026-08-03T09:00:00Z" }),
    channel_id: "2220000000000000002" };
  page.serverSearch = async (path) => (path.startsWith("/api/v1/search?")
    ? searchAnswer([elsewhere, held], [searchedScope(), searchedScope({ channel: { ...CHANNEL, id: "2220000000000000002", label: "ops" }, whole: true, expanding: false })])
    : searchAnswer([held], [searchedScope()]));
  await searchServer(page, "answer");
  assert.equal(page.el("server-line").textContent, "No more hits on the server");
  await expandServer(page);
  assert.deepStrictEqual(page.el("server-hits").children.map((li) => li.getAttribute("data-id")), [],
    "a hit the page holds was drawn again");
  await page.el("search-all-channels").setChecked(true);
  await page.settle();
  page.expireTimers(SERVER_SEARCH_DELAY_MS);
  await page.settle();
  const asked = new URL(page.serverSearchCalls.at(-1), "http://fixture.test");
  assert.equal(asked.pathname, "/api/v1/search");
  assert.equal(asked.searchParams.get("below"), null, "every channel's newest, not below this page's floor");
  // `#1797`: another channel's top-level hit counts in main; in All that
  // bucket starts on, so it interleaves quoted at once (not a card: not
  // this channel), counted on its chip.
  assert.deepStrictEqual(page.el("server-hits").children.map((li) => li.getAttribute("data-id")), []);
  const chip = page.el("search-bucket-main");
  assert.equal(chip.hidden, false, "the main chip did not appear");
  assert.equal(chip.textContent, "1 in main");
  assert.equal(chip.getAttribute("aria-pressed"), "true");
  const quoted = page.el("discord-log").children.filter((li) => li.getAttribute("data-server-hit"));
  assert.deepStrictEqual(quoted.map((li) => li.getAttribute("data-id")), ["990"]);
  assert.equal(quoted[0].getAttribute("data-server-hit"), "quote");
  assert.ok(quoted[0].descendants().some((n) => n.textContent === "Show in channel"), "a hit has no way to its channel");
  assert.match(page.el("search-scope").textContent, / · server: 2 of 2 channels, all back to .+, 1 whole · /);
  // Counted once: the server's search of every channel includes this one's newest.
  assert.match(page.el("search-scope").textContent, / · 240 messages searched$/);
  assert.equal(page.el("search-further").hidden, true, "Search further back is one channel's");
});

test("`#3418 hide-channel`: a channel hidden from the picker is still searched, and its hit is drawn", async () => {
  // The owner's line: hidden "will still be available to search". The server's half is
  // proved over a real cache in tests/message_cache_serve.rs; this is the page's, where
  // a picker filter leaking into the channel list would drop the hit or its scope.
  const hidden = { id: "2220000000000000002", label: "build noise", alias: null, writable: true };
  const page = newPage(new Map([["vibe-talk.voice.picker-hidden-channels", JSON.stringify([hidden.id])]]));
  page.messageCache = messageCacheStatus();
  page.channels = [{ ...CHANNEL }, { ...hidden }];
  const data = threadData();
  page.threadingSupported = true;
  page.threads = data.threads;
  await signIn(page);
  await showDiscord(page, data.messages);
  await pickThread(page, "flat");
  assert.ok(page.el("discord-channel").children.some((option) => option.value === "*hidden"),
    "the premise: the channel isn't hidden from the picker");
  assert.ok(!page.el("discord-channel").children.some((option) => option.value === hidden.id && !option.hidden),
    "the premise: the picker still lists it");
  const held = page.messages.find((m) => m.id === "202");
  const elsewhere = { ...message({ id: "990", content: "a kestrel in the hidden channel", timestamp: "2026-08-03T09:00:00Z" }),
    channel_id: hidden.id };
  page.serverSearch = async (path) => (path.startsWith("/api/v1/search?")
    ? searchAnswer([elsewhere, held], [searchedScope(), searchedScope({ channel: { ...CHANNEL, id: hidden.id, label: "build noise" }, whole: true, expanding: false })])
    : searchAnswer([held], [searchedScope()]));
  await searchServer(page, "answer");
  await expandServer(page);
  await page.el("search-all-channels").setChecked(true);
  await page.settle();
  page.expireTimers(SERVER_SEARCH_DELAY_MS);
  await page.settle();
  const quoted = page.el("discord-log").children.filter((li) => li.getAttribute("data-server-hit"));
  assert.deepStrictEqual(quoted.map((li) => li.getAttribute("data-id")), ["990"],
    "search dropped a hidden channel's hit");
  assert.ok(quoted[0].descendants().some((n) => n.textContent === "Show in channel"),
    "a hidden channel's hit has no way to its channel");
  assert.match(page.el("search-scope").textContent, / · server: 2 of 2 channels, /);
});

test("`#1797 vibe-talk-search-bucket-toggles`: in a thread, this thread's server hits are cards and the other thread's wait behind its bucket chip", async () => {
  const page = await serverSearchPage("thread:spaces/A/threads/one & two");
  const first = { id: "spaces/A/threads/one & two", root_message_id: "201", is_root: true,
    reply_count: 1, reply_count_exact: true };
  const second = { id: "spaces/A/threads/another", root_message_id: "203", is_root: true,
    reply_count: 1, reply_count_exact: false, display_name: "x-y-z" };
  const inside = message({ id: "150", content: "an old kestrel in this thread", timestamp: "2026-08-02T09:00:00Z",
    thread: { ...first, is_root: false } });
  const outside = message({ id: "151", content: "a kestrel in the other thread", timestamp: "2026-08-03T09:00:00Z",
    thread: { ...second, is_root: false } });
  page.serverSearch = async () => searchAnswer([outside, inside], [searchedScope()]);
  await searchServer(page, "kestrel");
  // This thread's hit stands in the timeline as a normal card, with no tap.
  const cards = page.el("discord-log").children.filter((li) => li.getAttribute("data-server-hit"));
  assert.deepStrictEqual(cards.map((li) => li.getAttribute("data-id")), ["150"]);
  assert.equal(cards[0].getAttribute("data-server-hit"), "card");
  assert.ok(cards[0].descendants().some((node) => node.tagName === "mark" || node.tagName === "MARK"),
    "the placed card's hit is not highlighted like the loaded cards'");
  assert.deepStrictEqual(page.el("server-hits").children, [], "a snippet was drawn at the foot");
  // The other thread's hit waits behind its bucket chip, named for a thread view.
  const chip = page.el("search-bucket-threads");
  assert.equal(chip.hidden, false, "the other-threads chip did not appear");
  assert.equal(chip.textContent, "1 in other threads");
  assert.equal(chip.getAttribute("aria-pressed"), "false");
  const home = page.el("search-bucket-thread");
  assert.equal(home.textContent, "1 in this thread");
  assert.equal(home.getAttribute("aria-pressed"), "true");
  await chip.click();
  await page.settle();
  const placed = page.el("discord-log").children.filter((li) => li.getAttribute("data-server-hit"));
  assert.deepStrictEqual(placed.map((li) => li.getAttribute("data-id")), ["150", "151"],
    "the outside hit is not interleaved chronologically with this thread's");
  // `#2200`: an enabled bucket's in-channel hit is a normal result card,
  // whichever bucket admitted it — never the quote style.
  assert.equal(placed[1].getAttribute("data-server-hit"), "card");
  // A second tap puts the outside hit away; this thread's card stays.
  await chip.click();
  await page.settle();
  assert.deepStrictEqual(
    page.el("discord-log").children.filter((li) => li.getAttribute("data-server-hit")).map((li) => li.getAttribute("data-id")),
    ["150"]);
});

test("`#1797 vibe-talk-search-bucket-toggles`: in Main, main starts on as cards, threads wait, and a root counts once in main", async () => {
  const page = await serverSearchPage("main");
  const first = { id: "spaces/A/threads/one & two", root_message_id: "201", is_root: true,
    reply_count: 1, reply_count_exact: true };
  const second = { id: "spaces/A/threads/another", root_message_id: "203", is_root: true,
    reply_count: 1, reply_count_exact: false };
  const onMain = message({ id: "150", content: "an old kestrel on main", timestamp: "2026-08-02T09:00:00Z" });
  const root = message({ id: "151", content: "an old kestrel root", timestamp: "2026-08-03T09:00:00Z", thread: first });
  const reply = message({ id: "152", content: "an old kestrel reply", timestamp: "2026-08-04T09:00:00Z",
    thread: { ...second, is_root: false } });
  page.serverSearch = async () => searchAnswer([reply, root, onMain], [searchedScope()]);
  await searchServer(page, "kestrel");
  const mainChip = page.el("search-bucket-main");
  assert.equal(mainChip.textContent, "2 in main", "the root did not count once in main");
  assert.equal(mainChip.getAttribute("aria-pressed"), "true");
  const threadsChip = page.el("search-bucket-threads");
  assert.equal(threadsChip.textContent, "1 in threads");
  assert.equal(threadsChip.getAttribute("aria-pressed"), "false", "threads did not start off in Main");
  assert.equal(page.el("search-bucket-thread").hidden, true, "a this-thread chip showed outside a thread");
  const cards = page.el("discord-log").children.filter((li) => li.getAttribute("data-server-hit"));
  assert.deepStrictEqual(cards.map((li) => li.getAttribute("data-id")), ["150", "151"]);
  assert.ok(cards.every((li) => li.getAttribute("data-server-hit") === "card"), "main hits are not cards in Main");
  await threadsChip.click();
  await page.settle();
  const placed = page.el("discord-log").children.filter((li) => li.getAttribute("data-server-hit"));
  assert.deepStrictEqual(placed.map((li) => li.getAttribute("data-id")), ["150", "151", "152"]);
  // `#2200`: the threads bucket's in-channel hit stands as a normal card too.
  assert.equal(placed[2].getAttribute("data-server-hit"), "card");
});

// --- `#2200 vibe-talk-search-tab-counts-match-cards`: one fold, disjoint buckets -----------

/** A channel whose loaded messages and older server hits both speak of themes. */
async function foldPage(view = "main", holdOld = false, cache = messageCacheStatus()) {
  return foldPageOn(newPage(), view, cache, holdOld);
}

/** `foldPage` on a page the caller made (`#2269`: a read-only token's). */
async function foldPageOn(page, view = "main", cache = messageCacheStatus(), holdOld = false) {
  page.messageCache = cache;
  const first = { id: "spaces/A/threads/one & two", root_message_id: "201", is_root: true,
    reply_count: 1, reply_count_exact: true };
  const second = { id: "spaces/A/threads/another", root_message_id: "203", is_root: true,
    reply_count: 1, reply_count_exact: false };
  const messages = [
    message({ id: "200", content: "theme announcement" }),
    message({ id: "201", content: "themes root", thread: first }),
    message({ id: "202", content: "theme answer", thread: { ...first, is_root: false } }),
    message({ id: "203", content: "second root", thread: second }),
    message({ id: "204", content: "plain answer", thread: { ...second, is_root: false } }),
  ];
  const oldMain = message({ id: "150", content: "an old theme on main", timestamp: "2026-08-02T09:00:00Z" });
  if (holdOld) messages.unshift(oldMain);
  page.threadingSupported = true;
  page.threads = [first, second].map((thread) => ({
    id: thread.id, root: messages.find((m) => m.id === thread.root_message_id),
    title: thread.root_message_id === "201" ? "First discussion" : "Second discussion",
    reply_count: thread.reply_count, reply_count_exact: thread.reply_count_exact,
    updated_at: messages.find((m) => m.thread && m.thread.id === thread.id && !m.thread.is_root).timestamp,
  }));
  await signIn(page);
  await showDiscord(page, messages);
  await pickThread(page, view);
  const older = [
    ...(holdOld ? [] : [oldMain]),
    message({ id: "152", content: "a theme reply", timestamp: "2026-08-04T09:00:00Z", thread: { ...second, is_root: false } }),
    message({ id: "153", content: "more themes reply", timestamp: "2026-08-05T09:00:00Z", thread: { ...second, is_root: false } }),
  ];
  // The server's copy answers by the same substring rule as the page.
  page.serverSearch = async (path) => {
    const q = new URL(path, "http://fixture.test").searchParams.get("q") || "";
    return searchAnswer(older.filter((hit) => hit.content.includes(q)), [searchedScope()]);
  };
  return page;
}

const chipOf = (page, id) => page.el(`search-bucket-${id}`);
const chipCount = (page, id) => Number((chipOf(page, id).textContent.match(/^\d+/) || ["0"])[0]);
const foldSnapshot = (page) => ({
  main: [chipOf(page, "main").hidden, chipOf(page, "main").getAttribute("aria-pressed"), chipOf(page, "main").textContent],
  threads: [chipOf(page, "threads").hidden, chipOf(page, "threads").getAttribute("aria-pressed"), chipOf(page, "threads").textContent],
  transcripts: [chipOf(page, "transcripts").hidden, chipOf(page, "transcripts").getAttribute("aria-pressed"), chipOf(page, "transcripts").textContent],
  count: page.el("search-count").textContent,
  visible: unfiltered(page, "discord-log").map((row) => row.getAttribute("data-id")).sort(),
  styles: page.el("discord-log").children.filter((li) => li.getAttribute("data-server-hit"))
    .map((li) => li.getAttribute("data-server-hit")),
});

/** The owner's invariants, checked after every settled step. */
function assertFold(page, when) {
  for (const id of ["main", "threads", "transcripts"]) {
    assert.equal(chipOf(page, id).hidden, false, `${when}: the ${id} chip is missing (a lone chip stood)`);
  }
  const on = (id) => chipOf(page, id).getAttribute("aria-pressed") === "true";
  const sum = (on("main") ? chipCount(page, "main") : 0) + (on("threads") ? chipCount(page, "threads") : 0) +
    (on("transcripts") ? chipCount(page, "transcripts") : 0);
  const x = Number((page.el("search-count").textContent.match(/^\d+/) || ["-1"])[0]);
  assert.equal(x, sum, `${when}: the count's first number is not the sum of the selected chips`);
  const visible = unfiltered(page, "discord-log").map((row) => row.getAttribute("data-id"));
  assert.equal(new Set(visible).size, visible.length, `${when}: a card appears twice (buckets not disjoint)`);
  const expected = (on("main") ? chipCount(page, "main") : 0) + (on("threads") ? chipCount(page, "threads") : 0) +
    (on("transcripts") ? chipCount(page, "transcripts") : 0);
  assert.equal(visible.length, expected, `${when}: the selected chips' counts do not equal the cards shown`);
  assert.ok(foldSnapshot(page).styles.every((style) => style === "card"),
    `${when}: a result is not rendered as a normal card`);
}

test("`#2200 vibe-talk-search-tab-counts-match-cards`: one fold — chips sum to X, selected counts equal cards shown, Main and Threads disjoint", async () => {
  const page = await foldPage("main");
  await searchServer(page, "theme");
  // Loaded: 200 (main), 201 (root). Fresh: 150 (main), 152+153 (threads).
  assert.equal(chipOf(page, "main").textContent, "3 in main");
  assert.equal(chipOf(page, "threads").textContent, "2 in threads");
  // Wording: fresh hits beyond the loaded set are said as found/older.
  assert.equal(page.el("search-count").textContent, "3 found (2 loaded, 1 older)");
  // The long form is marked for its own line under the field (no wrap
  // beyond one line at phone width; the rule is in the stylesheet).
  assert.equal(page.el("search-count").getAttribute("data-form"), "found");
  assert.ok(cssBlock("#screen-main[data-search-rows][data-searching] .search-count[data-form=\"found\"]").includes("white-space: nowrap"),
    "the long form has no one-line rule of its own");
  assertFold(page, "fresh theme in Main");
  assert.deepStrictEqual(foldSnapshot(page).visible, ["150", "200", "201"],
    "with Threads off, no thread reply stands in Main");
  await chipOf(page, "threads").click();
  await page.settle();
  assertFold(page, "threads on in Main");
  assert.deepStrictEqual(foldSnapshot(page).visible, ["150", "152", "153", "200", "201"]);
  await chipOf(page, "threads").click();
  await page.settle();
  assertFold(page, "threads off again in Main");
  // Substring rule: "themes" is a strict subset of "theme", on both sides.
  await searchServer(page, "themes");
  assert.equal(chipOf(page, "main").textContent, "1 in main");
  assert.equal(chipOf(page, "threads").textContent, "1 in threads");
  assertFold(page, "fresh themes in Main");
});

test("`#2200 vibe-talk-search-tab-counts-match-cards`: in All, Main and Threads both start on and the fold still sums", async () => {
  const page = await foldPage("flat");
  await searchServer(page, "theme");
  assert.equal(chipOf(page, "main").getAttribute("aria-pressed"), "true", "Main does not start on in All");
  assert.equal(chipOf(page, "threads").getAttribute("aria-pressed"), "true", "Threads does not start on in All (owner 349)");
  assert.equal(chipOf(page, "main").textContent, "3 in main");
  assert.equal(chipOf(page, "threads").textContent, "3 in threads");
  assert.equal(page.el("search-count").textContent, "6 found (3 loaded, 3 older)");
  assertFold(page, "fresh theme in All");
  assert.deepStrictEqual(foldSnapshot(page).visible, ["150", "152", "153", "200", "201", "202"]);
});

test("`#3508 mobile-thread-list-blank` and `#3506 mobile-search-unread-only`: the bucket room is the rows the panel took, and the cards keep the short count", async () => {
  // The owner: "above the word thread list there is empty blank space for
  // no reason." The room was guessed from the width — two rows in every
  // two-row column, whatever the counts and the phone's font actually
  // wrapped to. The stylesheet now sizes it from the measured rows, one
  // through every chip to a line, and the one guess left excludes a
  // measured panel outright, so source order can't bring the blank back.
  // This host lays nothing out, so the browser walk
  // (tests/search_unread_only_browser.py, with tests/thread_list_heading_browser.py
  // over the list) holds the pixels.
  for (const [rows, room] of [["1", "3.7rem"], ["2", "calc(3.7rem + 2.9rem)"],
      ["3", "calc(3.7rem + 2 * 2.9rem)"], ["4", "calc(3.7rem + 3 * 2.9rem)"]]) {
    assert.ok(CSS.includes(`[data-bucket-rows="${rows}"] :is(#scroll-area, #side-column) {\n  --bucket-head: ${room};`),
      `${rows} measured rows don't size the room`);
  }
  assert.ok(CSS.includes('[data-search-rows][data-searching][data-bucket-head]:not([data-bucket-rows])'),
    "the unmeasured guess can outrank a measured panel on source order");
  assert.match(PAGE_CODE, /new ResizeObserver\(\(\) => noteBucketRows\(\)\)\.observe\(el\("search-bucket-row"\)\)/,
    "a rotation wouldn't move the room with the panel");
  // A search carried in from All: its count wore the long form there, with
  // a line of its own, and the cards' short count must not keep that line.
  const page = await foldPage("flat");
  await searchServer(page, "theme");
  assert.equal(page.el("search-count").getAttribute("data-form"), "found");
  assert.equal(page.el("screen-main").hasAttribute("data-search-count-line"), true,
    "the long count's line isn't priced on the screen");
  await pickThread(page, "threads");
  assert.match(page.el("search-count").textContent, /threads?$/);
  assert.equal(page.el("search-count").getAttribute("data-form"), "",
    "the long form followed the search into the thread list");
  assert.equal(page.el("screen-main").hasAttribute("data-search-count-line"), false,
    "the thread list kept room for a count line it doesn't draw");
});

test("`#2200 vibe-talk-search-tab-counts-match-cards`: an edited query lands where the fresh query lands, over random edit sequences", async () => {
  let seed = 2200;
  const rnd = () => { seed = (seed * 1103515245 + 12345) % 2147483648; return seed / 2147483648; };
  const words = ["theme", "themes", "them", "theme", "themes", "the", "theme"];
  for (let round = 0; round < 3; round += 1) {
    const page = await foldPage("main");
    let query = "";
    const steps = 4 + Math.floor(rnd() * 3);
    for (let step = 0; step < steps; step += 1) {
      const target = words[Math.floor(rnd() * words.length)];
      // Edit toward the target one keystroke at a time, as the owner did.
      while (query !== target) {
        query = target.startsWith(query) ? target.slice(0, query.length + 1) : query.slice(0, -1);
        await page.el("search-field").setValue(query);
        await page.settle();
      }
      page.expireTimers(SERVER_SEARCH_DELAY_MS);
      await page.settle();
      if (chipOf(page, "main").hidden) {
        // The fold is not standing for these words (no hit anywhere the
        // server searched): nothing to fold, and that is said, not shown.
        continue;
      }
      assertFold(page, `round ${round} step ${step} query "${query}"`);
      if (rnd() < 0.5) {
        await chipOf(page, "threads").click();
        await page.settle();
        assertFold(page, `round ${round} step ${step} after a threads toggle at "${query}"`);
        await chipOf(page, "threads").click();
        await page.settle();
      }
    }
    // End on a fresh identity so the toggles re-default, then compare with
    // a page that only ever typed the final query.
    await searchServer(page, "theme");
    assertFold(page, `round ${round} edited to theme`);
    const fresh = await foldPage("main");
    await searchServer(fresh, "theme");
    assert.deepStrictEqual(foldSnapshot(page), foldSnapshot(fresh),
      `round ${round}: the edited query's state differs from the fresh query's`);
  }
});

test("`#2200 vibe-talk-search-tab-counts-match-cards`: in a thread view X counts only that thread's bucket, never fresh hits from elsewhere", async () => {
  const page = await foldPage("thread:spaces/A/threads/one & two");
  await searchServer(page, "theme");
  // The thread holds 201 (root) and 202 (reply), both matching; the fresh
  // hits are a main note and the other thread's replies — on their chips,
  // but never in this thread's X. (The regression: "7 of 4 loaded".)
  assert.equal(page.el("search-count").textContent, "2 of 2 loaded",
    "the thread's count counts fresh hits from outside the thread");
  const x = Number(page.el("search-count").textContent.match(/^\d+/)[0]);
  const n = Number(page.el("search-count").textContent.match(/of (\d+)/)[1]);
  assert.ok(x <= n, `X (${x}) exceeds N (${n}) in a thread view`);
  assert.equal(chipOf(page, "thread").textContent, "2 in this thread");
});

test("`#2200 vibe-talk-search-tab-counts-match-cards`: a hit that loads for real moves within the fold and the counts do not move", async () => {
  const page = await foldPage("main");
  await searchServer(page, "theme");
  assertFold(page, "the hit still fresh from the server");
  const before = foldSnapshot(page);
  // The same channel, now holding hit 150 among its loaded messages (as a
  // load-older or a re-read would leave it): the server no longer returns
  // it as fresh, and the fold must not move.
  const loaded = await foldPage("main", true);
  await searchServer(loaded, "theme");
  assertFold(loaded, "the hit loaded for real");
  // The chips, X and the cards shown are the fold; the loaded denominator
  // and the row's origin (a real row now, not a placed card) legitimately
  // differ, and are not compared.
  const foldOf = (snap) => ({ main: snap.main, threads: snap.threads, transcripts: snap.transcripts,
    x: snap.count.split(" ")[0], visible: snap.visible });
  assert.deepStrictEqual(foldOf(foldSnapshot(loaded)), foldOf(before),
    "a hit moving from the fresh half of the fold to the loaded half changed a count or a card");
});

const THREAD_ONE = "thread:spaces/A/threads/one & two";
const scopeShown = (page) => unfiltered(page, "discord-log").map((row) => row.getAttribute("data-id")).sort();
const searchAsks = (page) => page.serverSearchCalls.filter((path) => path.includes("/search?"));

test("`#2251 vibe-talk-search-current-view-scope`: the field says what it searches — the view it is opened over", async () => {
  const page = await foldPage("main");
  await search(page, "theme");
  await page.settle();
  const field = page.el("search-field");
  assert.equal(field.getAttribute("placeholder"), "Search Main");
  assert.match(field.getAttribute("aria-label"), /^Search Main; Enter searches older messages; Up and Down recall previous searches$/);
  await pickThread(page, "flat");
  assert.equal(field.getAttribute("placeholder"), "Search All");
  await pickThread(page, THREAD_ONE);
  assert.equal(field.getAttribute("placeholder"), "Search this thread");
  assert.match(field.getAttribute("aria-label"), /^Search this thread; /);
  // NEGATIVE CONTROL: the words follow the view back out, never stick.
  await page.el("thread-back").click();
  await page.settle();
  assert.notEqual(field.getAttribute("placeholder"), "Search this thread", "the thread's words outlived the thread");
});

test("`#2251 vibe-talk-search-current-view-scope`: a thread with no hit of its own stands its row — 0 in this thread, pressed, beside the offers, held messages counted", async () => {
  const page = await foldPage(THREAD_ONE);
  // "announcement" is said only by 200, a top-level message the page HOLDS
  // (All and Main loaded it) and the server's older copy does not return:
  // on main this showed "0 of 2 loaded" and no row at all.
  await searchServer(page, "announcement");
  assert.equal(page.el("search-bucket-row").hidden, false, "the row stayed down: no visible way to widen");
  assert.equal(chipOf(page, "thread").textContent, "0 in this thread");
  assert.equal(chipOf(page, "thread").getAttribute("aria-pressed"), "true", "the scope is not the pressed chip");
  assert.equal(chipOf(page, "main").textContent, "1 in main", "a held match outside the thread was not offered");
  assert.equal(chipOf(page, "main").getAttribute("aria-pressed"), "false", "an outside bucket started on in a thread");
  assert.equal(chipOf(page, "threads").textContent, "0 in other threads");
  assert.deepStrictEqual(scopeShown(page), [], "an outside hit stood before the reader asked");
  assert.equal(page.el("search-count").textContent, "0 of 2 loaded");
  await chipOf(page, "main").click();
  await page.settle();
  assert.deepStrictEqual(scopeShown(page), ["200"], "the offer did not place its hit");
  assert.equal(page.el("search-count").textContent, "1 found (0 in this thread, 1 elsewhere)");
  assert.ok(foldSnapshot(page).styles.every((style) => style === "card"), "the placed hit is not a normal card");
});

test("`#2251 vibe-talk-search-current-view-scope`: a thread's None match does not say the search falls short of the server's whole history", async () => {
  // The server holds every channel whole (`#595 cache-full-history`). A
  // thread's search is the thread's, asked of the server from the newest,
  // and its row offers what main and the other threads hold.
  const whole = messageCacheStatus({ max_days: 65535, history: { mode: "full", channels: 3, complete: 3 } });
  const page = await foldPage(THREAD_ONE, false, whole);
  await searchServer(page, "announcement");
  assert.equal(chipOf(page, "main").textContent, "1 in main");
  const thread = page.el("search-empty").textContent;
  assert.match(thread, /None match\.$/, "the thread's own sentence is gone");
  assert.doesNotMatch(thread, /This server holds/, "a thread's search said it does not reach the server's history");
  // NEGATIVE CONTROL: a channel view's None match still says it.
  await pickThread(page, "main");
  await searchServer(page, "zebra");
  assert.match(page.el("search-empty").textContent,
    /None match\. This server holds the complete history of this channel, which this search does not reach yet\./);
});

// `#2269 vibe-talk-search-reach-sentence-beside-server-hits`. Every channel whole on the server
// (`#595`), and a word only the server's older copy holds ("old theme": 150, older than every loaded row).
const REACH = /This server holds the complete history of this channel, which this search does not reach yet\./;
const wholeHistory = () => messageCacheStatus({ max_days: 65535, history: { mode: "full", channels: 3, complete: 3 } });
const wholeScope = (fields = {}) => searchedScope({ whole: true, expanding: false, ...fields });
const oldMainHit = () => message({ id: "150", content: "an old theme on main", timestamp: "2026-08-02T09:00:00Z" });

for (const view of ["flat", "main"]) {
  test(`\`#2269\`: in ${view === "flat" ? "All" : "Main"}, a server answer over the whole history with its hit standing says no reach sentence`, async () => {
    const page = await foldPage(view, false, wholeHistory());
    page.serverSearch = async () => searchAnswer([oldMainHit()], [wholeScope()]);
    await searchServer(page, "old theme");
    assert.equal(chipOf(page, "main").textContent, "1 in main", "the server's hit is not counted on its chip");
    assert.equal(chipOf(page, "main").getAttribute("aria-pressed"), "true", "the hit's chip is not pressed");
    // `#2435`: a zero part is dropped, and the line says what stands below instead of "None match.".
    assert.match(page.el("search-count").textContent, /^1 found \(1 older\)$/, "the count does not say the older hit");
    const said = page.el("search-empty").textContent;
    assert.match(said, /^No match in the \d+ loaded messages?; 1 older match shown below\./, "the loaded messages' part of the line went");
    assert.doesNotMatch(said, /None match|scattered/, "the line contradicts the hit's card standing below");
    assert.doesNotMatch(said, REACH, "the line says the search does not reach the history its hit came from");
  });
}

test("`#2269`: the reach sentence stays while no server answer covers the whole history — copy closed, ask failed, answer pending, more to fetch", async () => {
  // Answer pending: the ask has not come back.
  let page = await foldPage("flat", false, wholeHistory());
  let release = () => {};
  page.serverSearch = () => new Promise((done) => { release = () => done(searchAnswer([oldMainHit()], [wholeScope()])); });
  await searchServer(page, "old theme");
  assert.equal(page.el("server-line").textContent, "Searching the server…");
  assert.match(page.el("search-empty").textContent, REACH, "a pending answer dropped the sentence");
  // ...and it goes the moment the answer lands, with no new keystroke.
  release();
  await page.settle();
  await page.settle();
  assert.equal(chipOf(page, "main").textContent, "1 in main");
  assert.doesNotMatch(page.el("search-empty").textContent, REACH, "the landed answer left the sentence standing");

  // The ask failed.
  page = await foldPage("flat", false, wholeHistory());
  page.serverSearch = async () => json(502, { error: "chat_error", detail: "the server is restarting" });
  await searchServer(page, "old theme");
  assert.equal(page.el("server-line").textContent, "The server could not be searched — tap for details");
  assert.match(page.el("search-empty").textContent, REACH, "a failed ask dropped the sentence");

  // The ask was refused for this channel.
  page = await foldPage("flat", false, wholeHistory());
  page.serverSearch = async () => searchAnswer([], [{ ...wholeScope(), state: "not_searched", reason: "not_kept",
    examined: 0, searched_back_to_ms: undefined, held_from_ms: undefined }]);
  await searchServer(page, "old theme");
  assert.match(page.el("search-empty").textContent, REACH, "a refused ask dropped the sentence");

  // More to fetch: the answer stopped on its budget.
  page = await foldPage("flat", false, wholeHistory());
  const resume = Date.parse("2026-08-03T00:00:00Z");
  page.serverSearch = async () => searchAnswer([oldMainHit()], [wholeScope({ resume_below_ms: resume })], { resume_below_ms: resume });
  await searchServer(page, "old theme");
  assert.equal(chipOf(page, "main").textContent, "1 in main", "the partial answer's hit is not counted");
  assert.match(page.el("search-empty").textContent, REACH, "an answer with more to fetch dropped the sentence");

  // The copy closed to this device (a read-only token never asks the server).
  page = newPage();
  page.tokenScope = "read";
  page = await foldPageOn(page, "flat", wholeHistory());
  await searchServer(page, "old theme");
  assert.equal(page.serverSearchCalls.length, 0, "a closed copy was asked");
  assert.match(page.el("search-empty").textContent, REACH, "a closed copy dropped the sentence");
});

test("`#2251 vibe-talk-search-current-view-scope`: in a thread, the offers count main and the other threads whole — held and the server's — each once", async () => {
  const page = await foldPage(THREAD_ONE);
  await searchServer(page, "theme");
  // Thread: 201 and 202, both on screen. Main: 200 (held) and 150 (the
  // server's). Other threads: 152 and 153 (the server's).
  assert.equal(chipOf(page, "thread").textContent, "2 in this thread");
  assert.equal(chipOf(page, "main").textContent, "2 in main");
  assert.equal(chipOf(page, "threads").textContent, "2 in other threads");
  assert.equal(page.el("search-count").textContent, "2 of 2 loaded", "outside offers counted before they were chosen");
  assert.deepStrictEqual(scopeShown(page), ["201", "202"]);
  await chipOf(page, "threads").click();
  await page.settle();
  assert.deepStrictEqual(scopeShown(page), ["152", "153", "201", "202"]);
  assert.equal(page.el("search-count").textContent, "4 found (2 in this thread, 2 elsewhere)");
  await chipOf(page, "main").click();
  await page.settle();
  const ids = scopeShown(page);
  assert.deepStrictEqual(ids, ["150", "152", "153", "200", "201", "202"]);
  assert.equal(new Set(ids).size, ids.length, "a card appears twice");
  assert.equal(page.el("search-count").textContent, "6 found (2 in this thread, 4 elsewhere)");
});

test("`#2251 vibe-talk-search-current-view-scope`: a thread view asks once, from the newest, and typing asks once per pause", async () => {
  const page = await foldPage("flat");
  await searchServer(page, "theme");
  const before = searchAsks(page).length;
  assert.match(searchAsks(page).at(-1), /[?&]below=/, "All asks below its loaded floor");
  await pickThread(page, THREAD_ONE);
  page.expireTimers(SERVER_SEARCH_DELAY_MS);
  await page.settle();
  assert.equal(searchAsks(page).length, before + 1, "entering the thread did not ask exactly once");
  assert.doesNotMatch(searchAsks(page).at(-1), /[?&]below=/, "the thread view's ask kept a floor");
  // Another thread reads the same answer: no new ask.
  await pickThread(page, "thread:spaces/A/threads/another");
  page.expireTimers(SERVER_SEARCH_DELAY_MS);
  await page.settle();
  assert.equal(searchAsks(page).length, before + 1, "moving between threads asked again");
  // Typing in the thread: no ask per keystroke, one after the pause.
  for (const query of ["them", "theme", "themes", "theme"]) {
    await page.el("search-field").setValue(query);
    await page.settle();
  }
  assert.equal(searchAsks(page).length, before + 1, "a keystroke asked before the typing paused");
  await page.el("search-field").setValue("themes");
  await page.settle();
  page.expireTimers(SERVER_SEARCH_DELAY_MS);
  await page.settle();
  assert.equal(searchAsks(page).length, before + 2, "the pause did not ask exactly once");
});

test("`#2251 vibe-talk-search-current-view-scope`: Back from a thread keeps the search and lands on the parent view's defaults", async () => {
  const page = await foldPage("flat");
  await searchServer(page, "theme");
  await pickThread(page, THREAD_ONE);
  page.expireTimers(SERVER_SEARCH_DELAY_MS);
  await page.settle();
  assert.equal(chipOf(page, "thread").getAttribute("aria-pressed"), "true");
  await page.el("thread-back").click();
  await page.settle();
  page.expireTimers(SERVER_SEARCH_DELAY_MS);
  await page.settle();
  assert.equal(page.el("thread-select").value, "flat", "Back did not land on All");
  assert.equal(page.el("search-field").value, "theme", "Back dropped the search");
  assert.equal(page.el("search-field").hidden, false, "Back closed the search");
  assert.equal(page.el("search-field").getAttribute("placeholder"), "Search All");
  assert.equal(chipOf(page, "thread").hidden, true, "the thread's chip outlived the thread");
  assert.equal(chipOf(page, "main").getAttribute("aria-pressed"), "true");
  assert.equal(chipOf(page, "threads").getAttribute("aria-pressed"), "true");
  assertFold(page, "back in All");
});

test("`#2251 vibe-talk-search-current-view-scope`: a search typed inside a thread follows Back to the view held behind it", async () => {
  const page = await foldPage("flat");
  await pickThread(page, THREAD_ONE);
  await searchServer(page, "theme");
  assert.equal(chipOf(page, "threads").textContent, "2 in other threads");
  await page.el("thread-back").click();
  await page.settle();
  page.expireTimers(SERVER_SEARCH_DELAY_MS);
  await page.settle();
  assert.equal(page.el("thread-select").value, "flat");
  assert.equal(page.el("search-field").value, "theme");
  // All's own search, not the thread's left standing: its chips' words and
  // defaults, and a count over All's rows.
  assert.equal(chipOf(page, "threads").textContent, "3 in threads", "the thread's chips outlived Back");
  assert.equal(chipOf(page, "main").getAttribute("aria-pressed"), "true");
  assert.equal(chipOf(page, "threads").getAttribute("aria-pressed"), "true");
  assertFold(page, "back in All after a search typed in the thread");
});

test("`#605 server-side-search`: the line never says the server searched further back than it says it did", async () => {
  const page = await serverSearchPage();
  // A budget spent above the stretch the server vouches for: no reach to claim.
  page.serverSearch = async () => searchAnswer([], [searchedScope({ searched_back_to_ms: undefined,
    resume_below_ms: 1_700_000_000_000 })], { resume_below_ms: 1_700_000_000_000 });
  await searchServer(page, "kestrel");
  await expandServer(page);
  assert.match(page.el("search-scope").textContent, / · server: its newest part searched so far \(still expanding\) · /);
  // Every row held searched, none of it vouched whole.
  page.serverSearch = async () => searchAnswer([], [searchedScope({ searched_back_to_ms: undefined,
    held_from_ms: undefined, expanding: false })]);
  await searchServer(page, "heron");
  await expandServer(page);
  assert.match(page.el("search-scope").textContent, / · server: all it holds searched, with gaps · /);
  // NEGATIVE CONTROL: a reach the server says is said.
  page.serverSearch = async () => searchAnswer([], [searchedScope({ whole: true, expanding: false })]);
  await searchServer(page, "otter");
  await expandServer(page);
  assert.match(page.el("search-scope").textContent, / · server: back to .+ \(complete\) · /);
});

test("`#2962`: a search of a saved copy whose account is still being checked claims neither whole nor fresh", async () => {
  const page = await serverSearchPage();
  page.serverSearch = async () => searchAnswer([], [searchedScope({ whole: true, expanding: false, stale_serve: true })]);
  await searchServer(page, "kestrel");
  await expandServer(page);
  const line = page.el("search-scope").textContent;
  assert.match(line, /saved copy; the account is still being checked/);
  assert.ok(!/\(complete\)/.test(line), `a stale-serve search claimed completeness: ${line}`);
  // NEGATIVE CONTROL: the same scope checked says complete and nothing of checking.
  page.serverSearch = async () => searchAnswer([], [searchedScope({ whole: true, expanding: false })]);
  await searchServer(page, "heron");
  await expandServer(page);
  assert.match(page.el("search-scope").textContent, /\(complete\)/);
  assert.ok(!/still being checked/.test(page.el("search-scope").textContent));
});

test("`#608 server-side-search`: a look that fails keeps watching and says so, and Stop then Search further back starts one watch, not two", async () => {
  const page = await serverSearchPage();
  page.serverSearch = async () => searchAnswer([], [searchedScope()]);
  const state = { channel_id: CHANNEL.id, server_mode: "full", mode: "full", settable: true, messages: 300,
    oldest_ms: Date.parse("2026-08-01T12:00:00Z"), walking: true, complete: false, cycle_pages: 3, queue_position: 0,
    now_ms: Date.now() };
  page.history.set(CHANNEL.id, state);
  await searchServer(page, "kestrel");
  await expandServer(page);
  const further = page.el("search-further");
  await further.click();
  await page.settle();
  page.historyFailure = { status: 502, error: "chat_error", detail: "the server is restarting" };
  page.expireTimers(SEARCH_FURTHER_POLL_MS);
  await page.settle();
  assert.match(page.el("search-scope").textContent, /gathering older history: the server is restarting/);
  page.historyFailure = null;
  page.expireTimers(SEARCH_FURTHER_POLL_MS);
  await page.settle();
  assert.match(page.el("search-scope").textContent, /gathering older history back to /, "the watch died after one failure");
  // Stop, and at once Search further back again: one watch, so each period asks once.
  await further.click();
  await further.click();
  await page.settle();
  const looks = () => page.historyCalls.filter((call) => call === `GET ${CHANNEL.id}`).length;
  const before = looks();
  page.expireTimers(SEARCH_FURTHER_POLL_MS);
  await page.settle();
  assert.equal(looks() - before, 1, "two watches ran at once");
});

test("`#605 server-side-search`: More from the server goes on below where its last answer stopped", async () => {
  const page = await serverSearchPage();
  const first = message({ id: "160", content: "kestrel one", timestamp: "2026-08-05T09:00:00Z" });
  const second = message({ id: "140", content: "kestrel two", timestamp: "2026-08-01T09:00:00Z" });
  const resume = Date.parse("2026-08-04T00:00:00Z");
  page.serverSearch = async (path) => (new URL(path, "http://fixture.test").searchParams.get("below") === String(resume)
    ? searchAnswer([second], [searchedScope()])
    : searchAnswer([first], [searchedScope({ resume_below_ms: resume })], { resume_below_ms: resume }));
  await searchServer(page, "kestrel");
  await expandServer(page);
  assert.match(page.el("search-scope").textContent, / · server: back to .+ so far \(still expanding\) · /);
  assert.equal(page.el("server-more").hidden, false);
  await page.el("server-more").click();
  await page.settle();
  // `#1786`: both pages' hits stand in the timeline as cards, oldest first.
  assert.deepStrictEqual(
    page.el("discord-log").children.filter((li) => li.getAttribute("data-server-hit")).map((li) => li.getAttribute("data-id")),
    ["140", "160"]);
  assert.equal(page.el("server-more").hidden, true);
  assert.match(page.el("search-scope").textContent, / · 245 messages searched$/);
});

test("`#608 server-side-search`: Search further back asks the server to gather this channel next, watches it grow, searches again, and Stop takes it back", async () => {
  const page = await serverSearchPage();
  let oldest = Date.parse("2026-08-01T12:00:00Z");
  page.serverSearch = async () => searchAnswer([], [searchedScope({ held_from_ms: oldest, searched_back_to_ms: oldest })]);
  const state = () => ({ channel_id: CHANNEL.id, server_mode: "full", mode: "full", settable: true, messages: 300,
    oldest_ms: oldest, reached_ms: oldest, walking: true, complete: false, cycle_pages: 12, pages_per_hour: 60,
    days_per_hour: 2, eta_s: 600, queue_position: 0, requests_per_minute: 20, requests_last_minute: 3,
    now_ms: Date.now() });
  page.history.set(CHANNEL.id, state());
  await searchServer(page, "kestrel");
  await expandServer(page);
  const further = page.el("search-further");
  assert.equal(further.hidden, false, "Search further back was not offered over a copy that is not whole");
  await further.click();
  await page.settle();
  assert.deepStrictEqual(page.historyCalls, [`POST ${CHANNEL.id} prioritize`]);
  assert.equal(further.textContent, "Stop gathering older history");
  assert.match(page.el("search-scope").textContent, / · gathering older history back to .+, about 10 min left · /);
  // The walk reaches further back: the page sees it on its next look, and searches the copy again.
  const searched = page.serverSearchCalls.length;
  oldest = Date.parse("2026-07-01T12:00:00Z");
  page.history.set(CHANNEL.id, state());
  page.expireTimers(SEARCH_FURTHER_POLL_MS);
  await page.settle();
  assert.equal(page.historyCalls.at(-1), `GET ${CHANNEL.id}`);
  page.expireTimers(SERVER_SEARCH_DELAY_MS);
  await page.settle();
  assert.equal(page.serverSearchCalls.length, searched + 1, "the copy grew and was not searched again");
  // Stop: the bump is taken back and nothing more is asked.
  await further.click();
  await page.settle();
  assert.equal(page.historyCalls.at(-1), `DELETE ${CHANNEL.id} prioritize`);
  assert.equal(further.textContent, "Search further back");
  const looked = page.historyCalls.length;
  page.expireTimers(SEARCH_FURTHER_POLL_MS);
  await page.settle();
  assert.equal(page.historyCalls.length, looked, "the page went on watching after Stop");
  // NEGATIVE CONTROL: a server that gathers no history says so, and nothing is watched.
  page.historyFailure = { status: 409, error: "history_backfill_off", detail: "the backfill is off" };
  await further.click();
  await page.settle();
  assert.match(page.el("search-scope").textContent, /gathering older history: the server does not gather history for this channel/);
});

test("`#404 threads-unpack-all`: Unpack is a chip in the cards' heading, Pack all means cards alone, u is in the help", async () => {
  assertMarkupContains("side-heading", "side-unpack");
  const tag = /<button\s+id="side-unpack"[^>]*>/.exec(HTML_CODE)[0];
  assert.match(tag, /aria-pressed="false"/);
  assert.match(HTML_CODE, /id="side-unpack"[^>]*>Pack all<\/button>/);
  const { page } = await unpackPage();
  const toggle = page.el("side-unpack");
  assert.equal(toggle.hidden, false, "the toggle is not offered over the cards");
  assert.equal(toggle.getAttribute("aria-pressed"), "false");
  assert.equal(toggle.getAttribute("aria-keyshortcuts"), "U", "the toggle does not name its key");
  assert.deepStrictEqual(unpackRows(page, "spaces/A/threads/sum"), [], "off, messages are already unpacked");
  assert.ok(page.el("keyboard-keys").text().includes("Unpack"), "the ? help does not list the key");
  // `#2691`: one Packed/Unpacked toggle; u and a press go between the two.
  await page.documentEvent("keydown", { key: "u" });
  await page.settle();
  assert.equal(toggle.getAttribute("aria-pressed"), "true", "u did not go to Unpacked");
  assert.equal(toggle.text(), "Unpack msgs");
  assert.equal(page.storage.get(UNPACK_STORAGE), "unpacked", "the choice was not kept on the device");
  assert.ok(unpackRows(page, "spaces/A/threads/sum").length > 0, "Unpacked left a thread packed");
  await toggle.click();
  await page.settle();
  assert.equal(toggle.text(), "Pack all");
  assert.deepStrictEqual(unpackRows(page, "spaces/A/threads/sum"), [], "Pack all left rows behind");
  assert.equal(page.storage.get(UNPACK_STORAGE), "packed");
});

test("`#1734 vibe-talk-search-view-scroll-default`: entering a search stays on a visible hit, else goes to the newest hits", async () => {
  const page = newPage();
  await signIn(page);
  // Forty messages; "needle" only in the last fifteen, "haystack" in every one.
  await showDiscord(page, Array.from({ length: 40 }, (_u, i) =>
    message({ id: String(i + 1), content: `haystack note ${i}${i >= 25 ? " needle" : ""}` })));
  const area = page.el("scroll-area");
  assert.ok(area.scrollHeight > area.clientHeight * 2, "the fixture list does not overflow, so this proves nothing");
  // Read from the top: no needle on screen.
  area.scrollTop = 0;
  await search(page, "needle");
  const foot = area.scrollHeight - area.clientHeight;
  assert.ok(Math.abs(area.scrollTop - foot) <= 2, `no hit on screen: reader left at ${area.scrollTop}, foot is ${foot}`);
  // Clear, park mid-list on a haystack row, and search haystack: a hit is on screen, so stay.
  await page.el("search-toggle").click();
  await page.settle();
  area.scrollTop = Math.round(foot / 2);
  await page.settle();
  const anchor = page.el("discord-log").children.find((li) => li.getBoundingClientRect().bottom > area.getBoundingClientRect().top);
  const anchorTop = anchor.getBoundingClientRect().top;
  const parked = area.scrollTop;
  await search(page, "haystack");
  assert.ok(Math.abs(area.scrollTop - parked) <= 2, `a hit was on screen but the reader moved from ${parked} to ${area.scrollTop}`);
  assert.ok(Math.abs(anchor.getBoundingClientRect().top - anchorTop) <= 2, "the row under the reader's eye moved");
});

test("`#2260 vibe-talk-search-barely-overflowing-list-clamp`: a reader at the head keeps the head when the search leaves a list a few pixels taller than the screen", async () => {
  // Thirty messages; "needle" only in the last three, so a reader at the head has no hit on
  // screen and the row they read goes. The screen is then sized so the needle rows overflow it by
  // a few pixels: the reader is at the head and, within the slack, at the newest line too.
  const page = newPage();
  await signIn(page);
  await showDiscord(page, Array.from({ length: 30 }, (_u, i) =>
    message({ id: String(i + 1), content: `haystack note ${i}${i >= 27 ? " needle" : ""}` })));
  const area = page.el("scroll-area");
  await search(page, "needle");
  await page.settle();
  const filtered = area.scrollHeight;
  await page.el("search-field").setValue("");
  await page.settle();
  area.clientHeight = filtered - 6;
  await page.settle();
  assert.ok(area.scrollHeight > area.clientHeight * 2, "the unfiltered list does not overflow, so this proves nothing");
  area.scrollTop = 0;
  await page.settle();
  const tops = [];
  const head = () => {
    const shown = unfiltered(page, "discord-log");
    return shown.length ? { id: shown[0].getAttribute("data-id"), top: shown[0].getBoundingClientRect().top } : null;
  };
  await page.el("search-field").setValue("needle");
  const atKey = { scrollTop: area.scrollTop, head: head() };
  for (let i = 0; i < 6; i += 1) {
    await page.settle();
    tops.push({ scrollTop: area.scrollTop, head: head() });
  }
  const overflow = area.scrollHeight - area.clientHeight;
  assert.ok(overflow > 0 && overflow <= 24, `the needle list overflows by ${overflow}px, not by a few, so this proves nothing`);
  assert.equal(atKey.scrollTop, 0, `the key's own change moved the head reader to ${atKey.scrollTop}`);
  for (const seen of tops) {
    assert.equal(seen.scrollTop, 0, `after the key the head reader was moved to ${seen.scrollTop} (the foot followed, then clamped)`);
    assert.equal(seen.head && seen.head.id, atKey.head.id, "the head row changed after the key");
    assert.ok(Math.abs(seen.head.top - atKey.head.top) <= 0.5, `the head row moved from ${atKey.head.top} to ${seen.head.top}`);
  }
});

test("`#2423 search-escape-clear-moves-found-message`: closing after a search entry landed the reader on the newest hits keeps the hit they found where it stands", async () => {
  // The owner, 2026-11-27: "when I find a message and I press escape to clear the search. The
  // highlighted message doesn't stay put on screen." Typing "needle" from a parked place with no hit
  // on screen lands the reader on the newest hits (`#1734`); they found one there, and closing the bar
  // (here with the X) keeps it at its top, where `#1968` used to take them back to the parked row.
  const run = async (script) => {
    const page = newPage(new Map(), script);
    await signIn(page);
    await showDiscord(page, Array.from({ length: 40 }, (_u, i) =>
      message({ id: String(i + 1), content: `haystack note ${i}${i >= 25 ? " needle" : ""}` })));
    const area = page.el("scroll-area");
    area.scrollTop = Math.round((area.scrollHeight - area.clientHeight) / 3);
    await page.settle();
    await search(page, "needle");
    const foot = area.scrollHeight - area.clientHeight;
    assert.ok(Math.abs(area.scrollTop - foot) <= 2, "the entry did not take the reader to the newest hits, so this proves nothing");
    // The hit the eye is on: the shown row nearest the middle of the list's box.
    const box = area.getBoundingClientRect();
    const middle = box.top + area.clientHeight / 2;
    const shown = unfiltered(page, "discord-log").filter((li) => {
      const r = li.getBoundingClientRect();
      return r.bottom > box.top && r.top < box.top + area.clientHeight;
    });
    const found = shown.reduce((best, li) => {
      const gap = (row) => Math.abs((row.getBoundingClientRect().top + row.getBoundingClientRect().bottom) / 2 - middle);
      return gap(li) < gap(best) ? li : best;
    });
    const before = found.getBoundingClientRect().top;
    await page.el("search-close").click();
    await page.settle();
    assert.equal(unfiltered(page, "discord-log").length, 40, "closing left the filter on");
    return { page, found, before };
  };
  const { found, before } = await run(SCRIPT);
  assert.ok(Math.abs(found.getBoundingClientRect().top - before) <= 0.5,
    `the found hit ${found.getAttribute("data-id")} moved from ${before} to ${found.getBoundingClientRect().top}`);
  // THE CONTROL: with no message found among the results, the close takes the reader back to the parked row.
  const unfound = await run(await brokenModule([{ file: "src/view/channel/filterplace.ts",
    find: "      const found = !standing && measureFound ? foundAnchor() : null;",
    replace: "      const found = null;" }]));
  assert.ok(Math.abs(unfound.found.getBoundingClientRect().top - unfound.before) > 1, "the test cannot see the found hit move");
});

test("`#2423 search-escape-clear-moves-found-message`: typed where hits stood and closed with nothing found, the parked row comes back where it stood (`#1968`, `#243`)", async () => {
  // The liaison's scope: only a reader who landed on a result, moved in the results or highlighted
  // one has found something. Typing "haystack" with hits on the screen lands nowhere; closing at once
  // keeps today's behaviour, the row read before the search where it stood.
  const page = newPage();
  await signIn(page);
  await showDiscord(page, Array.from({ length: 40 }, (_u, i) =>
    message({ id: String(i + 1), content: `haystack note ${i}${i % 3 === 0 ? " needle" : ""}` })));
  const area = page.el("scroll-area");
  area.scrollTop = Math.round((area.scrollHeight - area.clientHeight) / 3);
  await page.settle();
  const anchor = page.el("discord-log").children.find((li) => li.getBoundingClientRect().bottom > area.getBoundingClientRect().top);
  const anchorTop = anchor.getBoundingClientRect().top;
  const parked = area.scrollTop;
  await search(page, "needle");
  assert.ok(Math.abs(area.scrollTop - (area.scrollHeight - area.clientHeight)) > 2,
    "the entry took the reader to the newest hits, so this is not the case without a landing");
  await page.el("search-close").click();
  await page.settle();
  assert.equal(unfiltered(page, "discord-log").length, 40, "closing left the filter on");
  assert.ok(Math.abs(anchor.getBoundingClientRect().top - anchorTop) <= 2,
    `the parked row moved from ${anchorTop} to ${anchor.getBoundingClientRect().top}`);
  assert.ok(Math.abs(area.scrollTop - parked) <= 2, `closing moved the scroll from ${parked} to ${area.scrollTop}`);
});

test("`#1816 vibe-talk-search-history-up-arrow`: Up recalls the last search, Down gives the draft back, and Escape still closes", async () => {
  const page = newPage();
  recorded(page, "conv", TALKED_ABOUT);
  await signIn(page);
  await page.settle();
  const field = () => page.el("search-field");

  // No history yet: Up is the caret's own key, not swallowed, nothing recalled.
  await search(page, "runner");
  let event = await press(page, field(), "ArrowUp");
  assert.equal(event.defaulted, true, "Up with no history was swallowed");
  assert.equal(field().value, "runner");

  // Run two searches with Enter: Up at the cleared box recalls newest first, then older.
  await press(page, field(), "Enter");
  await page.el("search-field").setValue("mac");
  await press(page, field(), "Enter");
  await page.el("search-field").setValue("");
  event = await press(page, field(), "ArrowUp");
  assert.equal(event.defaulted, false, "a recalling Up was left to the caret");
  assert.equal(field().value, "mac", "Up at an empty box did not recall the last term");
  await press(page, field(), "ArrowUp");
  assert.equal(field().value, "runner");
  await press(page, field(), "ArrowUp");
  assert.equal(field().value, "runner", "Up walked past the oldest term");
  // The recalled term filters as if typed.
  assert.deepStrictEqual(unfiltered(page, "transcript").map(said), [
    "the mac runner stalled",
    "which runner do you mean",
    "a runner on the mac",
  ]);
  // Down walks newer, then past the newest restores the (empty) draft.
  await press(page, field(), "ArrowDown");
  assert.equal(field().value, "mac");
  await press(page, field(), "ArrowDown");
  assert.equal(field().value, "", "Down past the newest did not restore the draft");
  event = await press(page, field(), "ArrowDown");
  assert.equal(event.defaulted, true, "Down with no walk standing was swallowed");

  // Typing then Up keeps the typed draft for Down to return to.
  await page.el("search-field").setValue("half typed");
  await press(page, field(), "ArrowUp");
  assert.equal(field().value, "mac");
  await press(page, field(), "ArrowDown");
  assert.equal(field().value, "half typed", "Down did not return to the typed draft");

  // Editing a recalled term ends the walk: the next Up starts at the newest again.
  await press(page, field(), "ArrowUp");
  assert.equal(field().value, "mac");
  await page.el("search-field").setValue("mac edited");
  await press(page, field(), "ArrowUp");
  assert.equal(field().value, "mac", "Up after an edit did not start from the newest term");
  await press(page, field(), "ArrowDown");
  assert.equal(field().value, "mac edited");

  // Escape closes and clears as before, and the history survives for the next opening.
  await press(page, field(), "Escape");
  assert.equal(field().hidden, true, "Escape did not close the search");
  await page.el("search-toggle").click();
  await page.settle();
  await press(page, field(), "ArrowUp");
  assert.equal(field().value, "mac", "the history was lost when the bar closed");

  // The terms stand on the device, newest first, under their own key.
  assert.deepStrictEqual(JSON.parse(page.storage.get("vibe-talk.search-history")), ["mac", "runner"]);
});

// --- `#2425 vibe-talk-search-date-filter`: the calendar, the hint, and dates in the text ---------------

/** Whether the Dates panel stands open. */
const datesOpen = (page) => !page.el("search-dates-panel").hidden;

/** Open the Dates panel from the open bar. */
async function openDates(page) {
  await page.el("search-dates").click();
  await page.settle();
}

/** Give the search field the focus, as a browser tells it (`focus` on the field), and let the page restate. */
async function focusSearch(page) {
  const field = page.el("search-field");
  field.focus();
  await field.dispatch("focus", { type: "focus", target: field });
  await page.settle();
}

/** Take the focus off the search field, as a browser tells it (`blur` on the field). */
async function blurSearch(page) {
  const field = page.el("search-field");
  field.blur();
  await field.dispatch("blur", { type: "blur", target: field, relatedTarget: null });
  await page.settle();
}

/** Press Use dates and let the search the text now holds run. */
async function useDates(page) {
  await page.el("search-dates-use").click();
  await page.settle();
}

test("`#2425`: the calendar stands on the open bar over the channel, the hint shows the date syntax with a real example, and Last 7 writes an absolute after: the server is asked for", async () => {
  // The owner (2026-11-27): "support after: like gmail and remind me the syntax ... a calendar icon
  // in the search bar and clicking it should provide an option for last K days or since DATE".
  const page = await serverSearchPage();
  page.serverSearch = async () => searchAnswer([], [searchedScope()]);
  assert.equal(page.el("search-dates").hidden, true, "the calendar stands on a shut bar");
  await page.el("search-toggle").click();
  await page.settle();
  const button = page.el("search-dates");
  const hint = page.el("search-date-hint");
  assert.equal(button.hidden, false, "no calendar on the open bar");
  assert.equal(hint.hidden, false, "no syntax hint under the open bar");
  // The page's clock reads 2026-08-19: the example names today (`#2490`: worded as a suggestion).
  assert.equal(hint.textContent, "Try: after:7d · before:2026-08-19");
  // `#2490`: the field the bar focused, empty, with nothing else standing: the hint shows.
  await focusSearch(page);
  assert.equal(hint.hasAttribute("data-shown"), true, "the hint is not shown on the focused, empty field");
  assert.equal(button.getAttribute("aria-label"), "Dates: any time");
  assert.equal(button.getAttribute("aria-pressed"), "false");
  // As served: the calendar opens a dialog, and the field's description and name carry the syntax.
  assert.match(HTML_CODE, /<button id="search-dates"[^>]*aria-haspopup="dialog"[^>]*aria-controls="search-dates-panel"/);
  assert.match(HTML_CODE, /id="search-field"[^>]*aria-label="[^"]*after: and before: take a date[^"]*"[^>]*aria-describedby="search-date-hint"/);
  assert.match(HTML_CODE, /<div id="search-dates-panel" role="dialog"/);
  // Any time / Last / Between only: Since and Before are Between with one bound, so their rows
  // (and ids) are gone. On main this reads ["any", "last", "since", "before", "between"].
  assert.deepStrictEqual(
    [...HTML_CODE.matchAll(/name="search-dates-mode" value="([^"]+)"/g)].map((match) => match[1]),
    ["any", "last", "between"], "the Dates panel still offers a Since or Before row");
  assert.doesNotMatch(HTML_CODE, /id="search-dates-(since|before)/);
  assert.match(HTML_CODE, /id="search-dates-from"[^>]*aria-label="Between, first day \(optional\)"/);
  assert.match(HTML_CODE, /id="search-dates-to"[^>]*aria-label="Between, last day \(optional\)"/);

  await openDates(page);
  assert.equal(datesOpen(page), true, "the calendar opened no panel");
  assert.equal(button.getAttribute("aria-expanded"), "true");
  assert.equal(page.el("search-dates-any").checked, true, "with no date standing the panel says Any time");
  // Both bounds empty is still refused, with its words.
  await page.el("search-dates-from").setValue("");
  assert.equal(page.el("search-dates-between-mode").checked, true);
  assert.equal(page.el("search-dates-error").textContent, "Choose a first or last day");
  assert.equal(page.el("search-dates-preview").textContent, "");
  await page.el("search-dates-k7").click();
  assert.equal(page.el("search-dates-last").checked, true, "a K chip did not choose Last");
  assert.equal(page.el("search-dates-k7").getAttribute("aria-pressed"), "true");
  assert.equal(page.el("search-dates-preview").textContent, "Searches after:2026-08-12",
    "the panel does not say what it will write before it writes it");
  await useDates(page);
  assert.equal(datesOpen(page), false, "Use dates left the panel open");
  assert.equal(page.el("search-field").value, "after:2026-08-12", "Last 7 did not write the absolute day");
  assert.equal(button.getAttribute("aria-pressed"), "true", "the calendar does not say a date stands");
  assert.equal(button.getAttribute("aria-label"), "Dates: since Aug 12, 2026");
  // Something typed: the hint steps aside (it floats and takes no room, so nothing moves); the
  // calendar names the dates.
  assert.equal(hint.hasAttribute("data-shown"), false, "the hint stands over a typed search");
  // The same path typing takes: the server is asked with the date inside q.
  page.expireTimers(SERVER_SEARCH_DELAY_MS);
  await page.settle();
  const asked = new URL(page.serverSearchCalls.at(-1), "http://fixture.test");
  assert.equal(asked.searchParams.get("q"), "after:2026-08-12");
  assert.ok(asked.searchParams.get("tz") !== null, "the reader's zone did not go with it");

  // Clear takes the date out and the calendar goes quiet again.
  await openDates(page);
  // A lone absolute after:F pre-fills Between's first day (last empty), and the preview says
  // what one bound means.
  assert.equal(page.el("search-dates-between-mode").checked, true, "reopening blanked the standing date");
  assert.equal(page.el("search-dates-from").value, "2026-08-12");
  assert.equal(page.el("search-dates-to").value, "");
  assert.equal(page.el("search-dates-preview").textContent,
    "All messages from 2026-08-12 (on or after) · Searches after:2026-08-12");
  await page.el("search-dates-clear").click();
  await page.settle();
  assert.equal(page.el("search-field").value, "");
  assert.equal(button.getAttribute("aria-label"), "Dates: any time");
  assert.equal(hint.textContent, "Try: after:7d · before:2026-08-19");
  await focusSearch(page);
  assert.equal(hint.hasAttribute("data-shown"), true, "cleared, the hint did not come back on the focused field");
  // A tap on the hint opens the panel, as the calendar does.
  await page.el("search-date-hint").click();
  await page.settle();
  assert.equal(datesOpen(page), true, "a tap on the hint opened no panel");
  await page.el("search-dates-panel").dispatch("keydown", { key: "Escape", preventDefault: () => {} });
});

test("`#2490 search-date-hint-beside-empty-pins`: the date hint is a Try: suggestion in muted italic, never a chip, and shows only while the field is focused and empty with no other filter standing", async () => {
  // Owner-visible (liaison 1191): with Pinned in force in a channel with no pins, the hint stood right
  // above "No pinned messages in this channel yet", reading like three active (contradictory) date
  // filters hiding the pins.
  const page = await serverSearchPage();
  page.serverSearch = async () => searchAnswer([], [searchedScope()]);
  await page.el("search-toggle").click();
  await page.settle();
  const hint = page.el("search-date-hint");
  const shown = () => !hint.hidden && hint.hasAttribute("data-shown");

  // Worded as a suggestion, one example of each form: main's "after:2026-08-12 · after:7d ·
  // before:2026-08-19" read as three dates in force, two of them the same day.
  assert.equal(hint.textContent, "Try: after:7d · before:2026-08-19", "the hint does not read as a suggestion");
  assert.equal(hint.getAttribute("title"), "Dates: after:7d, after:2026-08-12, before:2026-08-19");
  // Focused and empty, nothing else standing: shown.
  await focusSearch(page);
  assert.equal(shown(), true, "no hint on the focused, empty field");

  // The focus gone (to the list, a toggle, anywhere): no hint over the open bar's empty field.
  await blurSearch(page);
  assert.equal(shown(), false, "the hint stands over an empty field that has no focus");
  await focusSearch(page);
  assert.equal(shown(), true, "focused again, the hint did not come back");

  // Typed: no hint; emptied while still focused: back.
  await search(page, "kestrel");
  await page.settle();
  assert.equal(shown(), false, "the hint stands over a typed search");
  await search(page, "");
  await page.settle();
  await focusSearch(page);
  assert.equal(shown(), true, "emptied, the focused field has no hint");

  // Pinned in force, nothing typed: never beside the pinned view's empty state, focused or not.
  await showPinned(page);
  assert.equal(page.el("pane-discord").hasAttribute("data-pinned-only"), true, "Pinned did not take");
  assert.equal(page.el("labels-button").getAttribute("data-active-label"), "pinned");
  assert.equal(shown(), false, "the date hint stands with Pinned in force");
  await focusSearch(page);
  assert.equal(shown(), false, "the date hint stands on the focused field with Pinned in force");
  await blurSearch(page);
  assert.equal(shown(), false, "the date hint stands on the blurred field with Pinned in force");
  await togglePinned(page);
  assert.equal(page.el("pane-discord").hasAttribute("data-pinned-only"), false, "All messages did not take");
  await focusSearch(page);
  assert.equal(shown(), true, "Pinned put away, the focused, empty field has no hint");

  // Links and Whose are filters too: either one standing puts the hint away.
  await page.el("links-filter").click();
  await page.settle();
  assert.equal(page.el("links-filter").getAttribute("aria-pressed"), "true", "Links did not turn on");
  await focusSearch(page);
  assert.equal(shown(), false, "the date hint stands with Links in force");
  await page.el("links-filter").click();
  await page.settle();
  await chooseAuthor(page, "mine");
  await focusSearch(page);
  assert.equal(shown(), false, "the date hint stands with Whose in force");
  await chooseAuthor(page, "everyone");
  await focusSearch(page);
  assert.equal(shown(), true, "every filter put away, the focused, empty field has no hint");

  // A press on the hint keeps the focus on the field (the hint takes none), so its click lands and
  // opens the Dates panel rather than the blur putting the hint away first.
  let kept = false;
  await hint.dispatch("mousedown", { type: "mousedown", target: hint, preventDefault: () => { kept = true; } });
  assert.equal(kept, true, "a press on the hint lets the field's focus go");
  await hint.click();
  await page.settle();
  assert.equal(datesOpen(page), true, "a tap on the hint opened no panel");
  await page.el("search-dates-panel").dispatch("keydown", { key: "Escape", preventDefault: () => {} });

  // Drawn as a caption line in the bar's own sheet (liaison 1204), never a chip and never a note
  // floating over the list: a child of the bar, hung from its outer foot across its whole width in its
  // fill and edge, painted under its controls, muted italic, left-aligned; hidden outright unless shown.
  assert.match(HTML_CODE, /<div id="search-float"[\s\S]*<p id="search-date-hint"[^>]*><\/p>\s*<\/div>/,
    "the hint is not a line of the bar's own sheet");
  assert.match(cssBlock("#search-date-hint:not([data-shown])"), /display:\s*none\s*!important/);
  const dress = cssBlock("#search-float > #search-date-hint:not([hidden])");
  assert.match(dress, /position:\s*absolute/);
  assert.match(dress, /top:\s*calc\(100% \+ 1px - var\(--hint-tuck\)\)/, "the caption does not hang from the bar's foot");
  assert.match(dress, /pointer-events:\s*none/, "the caption's reach over the bar's corners takes the bar's taps");
  assert.match(dress, /left:\s*-1px/);
  assert.match(dress, /right:\s*-1px/);
  assert.match(dress, /z-index:\s*-1/, "the caption paints over the bar's controls");
  assert.match(dress, /background:\s*var\(--panel\)/, "the caption is not in the bar's fill");
  assert.match(dress, /border-top:\s*0/);
  assert.match(dress, /font-style:\s*italic/);
  assert.match(dress, /color:\s*var\(--muted\)/);
  assert.match(dress, /text-align:\s*left/);
  assert.doesNotMatch(dress, /border-radius:\s*999px/, "the hint is drawn as a pill, a chip's shape");
  assert.match(cssBlock("#search-float > #search-date-hint:not([hidden])::after"), /pointer-events:\s*auto/,
    "the caption line itself takes no tap, so it cannot open the Dates panel");
  // Where Whose hangs the disc stands where the caption would hang (#2496): it steps aside.
  // The regime is the column's (`#3506`), so a narrow desk column steps aside with a phone.
  assert.match(cssBlock("#screen-main[data-search-hung] #search-date-hint"), /display:\s*none\s*!important/);
  // On a phone with Discuss's half sheet up, the list's scroll tools (Newest) stand where the hint
  // would: it steps aside, as on a short screen and under the keyboard.
  assert.match(cssBlockIn("not ((min-width: 900px) and (pointer: fine))", ":root[data-discuss-half] #search-date-hint"),
    /display:\s*none\s*!important/);
  assert.match(dress, /text-align:\s*left/);
});

test("`#2425`: the panel replaces only the dates it owns, keeps every other word, writes Between's last day inclusively, and refuses a day that is not one", async () => {
  const page = await serverSearchPage();
  page.serverSearch = async () => searchAnswer([], [searchedScope()]);
  await search(page, "deploy after:2026-08-01 \"after:2026-08-02\" x OR after:2026-08-05 -before:2026-07-01 after:2026-08-10");
  await page.settle();
  const button = page.el("search-dates");
  // The latest plain after: is the one that holds; the OR'd, negated and quoted ones are not the calendar's.
  assert.equal(button.getAttribute("aria-label"), "Dates: since Aug 10, 2026");
  await openDates(page);
  assert.equal(page.el("search-dates-between-mode").checked, true, "a lone absolute after: did not pre-fill Between");
  assert.equal(page.el("search-dates-from").value, "2026-08-10", "the panel did not pre-fill the standing date");
  assert.equal(page.el("search-dates-to").value, "");
  await page.el("search-dates-from").setValue("2026-08-11");
  assert.equal(page.el("search-dates-between-mode").checked, true, "a Between box did not choose Between");
  assert.equal(page.el("search-dates-preview").textContent,
    "All messages from 2026-08-11 (on or after) · Searches after:2026-08-11",
    "a lone first day is not explained in the preview");
  await page.el("search-dates-to").setValue("2026-08-15");
  assert.equal(page.el("search-dates-preview").textContent, "Searches after:2026-08-11 before:2026-08-16");
  await useDates(page);
  assert.equal(page.el("search-field").value,
    "deploy \"after:2026-08-02\" x OR after:2026-08-05 -before:2026-07-01 after:2026-08-11 before:2026-08-16",
    "the calendar did not replace exactly the dates it owns");
  assert.equal(button.getAttribute("aria-label"), "Dates: Aug 11 – Aug 15, 2026");
  assert.equal(page.el("search-dates").getAttribute("title"), "Dates: Aug 11 – Aug 15, 2026");

  // Either end may stay empty: Between with only a last day is a before:.
  await openDates(page);
  assert.equal(page.el("search-dates-from").value, "2026-08-11", "reopening blanked the range");
  assert.equal(page.el("search-dates-to").value, "2026-08-15");
  await page.el("search-dates-from").setValue("");
  // The last day (15th) is inclusive and the token is before:16th, so the words name the 16th.
  assert.equal(page.el("search-dates-preview").textContent,
    "All messages before 2026-08-16 · Searches before:2026-08-16",
    "a lone last day is not explained with the token's date");
  await useDates(page);
  assert.equal(page.el("search-field").value,
    "deploy \"after:2026-08-02\" x OR after:2026-08-05 -before:2026-07-01 before:2026-08-16");
  assert.equal(button.getAttribute("aria-label"), "Dates: before Aug 16, 2026");

  // A lone before:B pre-fills Between's inclusive last day B-1 (not B), and using the panel
  // unchanged writes before:B back exactly: no day gained or lost by reopening.
  await openDates(page);
  assert.equal(page.el("search-dates-between-mode").checked, true, "a lone before: did not pre-fill Between");
  assert.equal(page.el("search-dates-from").value, "");
  assert.equal(page.el("search-dates-to").value, "2026-08-15", "before:2026-08-16 pre-filled a last day other than the 15th");
  assert.equal(page.el("search-dates-preview").textContent, "All messages before 2026-08-16 · Searches before:2026-08-16");
  await useDates(page);
  assert.equal(page.el("search-field").value,
    "deploy \"after:2026-08-02\" x OR after:2026-08-05 -before:2026-07-01 before:2026-08-16",
    "reopening and using a lone before: unchanged moved it by a day");

  // A day that is not one is refused in the panel, with its words; the text is untouched.
  await openDates(page);
  await page.el("search-dates-from").setValue("2026-02-30");
  assert.equal(page.el("search-dates-between-mode").checked, true);
  await useDates(page);
  assert.equal(datesOpen(page), true, "an impossible date closed the panel");
  assert.equal(page.el("search-dates-error").hidden, false);
  assert.equal(page.el("search-dates-error").textContent, "2026-02-30 isn't a date");
  assert.equal(page.el("search-field").value,
    "deploy \"after:2026-08-02\" x OR after:2026-08-05 -before:2026-07-01 before:2026-08-16");
  // A range the wrong way round is refused too.
  await page.el("search-dates-from").setValue("2026-08-15");
  await page.el("search-dates-to").setValue("2026-08-11");
  await useDates(page);
  assert.equal(page.el("search-dates-error").textContent, "The first day is after the last");
  // Escape puts the panel away and the reader back in the field.
  await page.el("search-dates-panel").dispatch("keydown", { key: "Escape", preventDefault: () => {} });
  assert.equal(datesOpen(page), false, "Escape left the panel open");
  assert.equal(FakeElement.focused, page.el("search-field"), "Escape did not return the reader to the field");
  // The B-1 pre-fill crosses a month: before the 1st, the inclusive last day is the month before.
  await search(page, "deploy before:2026-09-01");
  await page.settle();
  await openDates(page);
  assert.equal(page.el("search-dates-between-mode").checked, true);
  assert.equal(page.el("search-dates-from").value, "");
  assert.equal(page.el("search-dates-to").value, "2026-08-31");
  assert.equal(page.el("search-dates-preview").textContent, "All messages before 2026-09-01 · Searches before:2026-09-01");
  await page.el("search-dates-panel").dispatch("keydown", { key: "Escape", preventDefault: () => {} });
});

test("`#2425`: typed after:7d and before:7d filter the loaded rows by the reader's today, and the hint says a typed relative day moves with today", async () => {
  const page = newPage();
  await signIn(page);
  await showDiscord(page, [
    message({ id: "901", content: "kestrel, long ago", timestamp: "2026-08-02T09:00:00Z" }),
    message({ id: "902", content: "kestrel, lately" }),
  ]);
  await search(page, "kestrel");
  await page.settle();
  assert.deepStrictEqual(matchedIds(page), ["901", "902"]);
  await search(page, "kestrel after:7d");
  await page.settle();
  assert.deepStrictEqual(matchedIds(page), ["902"], "after:7d let an older row through");
  assert.equal(page.el("search-dates").getAttribute("aria-label"), "Dates: last 7 days");
  assert.equal(page.el("search-dates").getAttribute("title"), "Dates: last 7 days, moving with today",
    "the calendar's title does not say a typed relative day moves with today");
  await openDates(page);
  assert.equal(page.el("search-dates-last").checked, true, "a typed after:7d did not pre-fill Last");
  assert.equal(page.el("search-dates-days").value, "7");
  await page.el("search-dates-panel").dispatch("keydown", { key: "Escape", preventDefault: () => {} });
  await search(page, "kestrel before:7d");
  await page.settle();
  assert.deepStrictEqual(matchedIds(page), ["901"], "before:7d kept a recent row");
  // A lone before: (relative too; today is the 19th, so B is the 12th) is Between ending B-1.
  await openDates(page);
  assert.equal(page.el("search-dates-between-mode").checked, true, "a typed before:7d did not pre-fill Between");
  assert.equal(page.el("search-dates-from").value, "");
  assert.equal(page.el("search-dates-to").value, "2026-08-11");
  assert.equal(page.el("search-dates-preview").textContent, "All messages before 2026-08-12 · Searches before:2026-08-12");
  await page.el("search-dates-panel").dispatch("keydown", { key: "Escape", preventDefault: () => {} });
  // A value that is no date stays a word, as the language says: nothing matches it here.
  await search(page, "kestrel after:7w");
  await page.settle();
  assert.deepStrictEqual(matchedIds(page), []);
  assert.equal(page.el("search-dates").getAttribute("aria-label"), "Dates: any time");
});

test("`#2425` follow-up: with a date window wholly above what is loaded, the step back offers no search before it and says those messages are outside the dates", async () => {
  // The liaison, on the #2425 evidence: with after:2026-11-20 standing, the list still offered
  // "Search before Nov 13, 12:00 AM", which lies outside the date window and can only answer empty.
  const { page, all } = await searchPage({ content: (i) => `message ${i}` });
  const chip = page.el("load-older");
  const day = searchMoment(page, all[20].timestamp);
  // A window reaching below the loaded floor keeps its search further back.
  await search(page, "message after:2026-08-10");
  await page.settle();
  assert.equal(chip.textContent, `Search before ${day}`, "a window reaching below the loaded floor lost its search further back");
  assert.equal(chip.disabled, false);
  // One wholly above it offers nothing, and says why.
  await search(page, "message after:2026-08-20");
  await page.settle();
  assert.equal(chip.textContent, `Before ${day}: outside your dates`);
  assert.equal(chip.disabled, true, "a search outside the dates can still be pressed");
  assert.equal(chip.getAttribute("aria-label"), null);
  const reads = searchReads(page).length;
  await page.el("search-field").dispatch("keydown", { key: "Enter", preventDefault: () => {} });
  await settleWalk(page);
  assert.equal(searchReads(page).length, reads, "Enter searched further back, outside the dates");
  // The date gone, the search further back is offered again.
  await search(page, "message");
  await page.settle();
  assert.equal(chip.textContent, `Search before ${day}`);
  assert.equal(chip.disabled, false);
});

test("`#3207`: hung search, history and replies reads time out into their existing failures", async () => {
  const timeout = sourceConstant("CHANNEL_READ_TIMEOUT_MS");
  { // Search route.
    const page = await serverSearchPage();
    page.serverSearch = () => new Promise(() => {});
    await searchServer(page, "kestrel");
    assert.equal(page.serverSearchCalls.length, 1);
    assert.ok(page.expireTimers(timeout) >= 1, "nothing bounded the search route");
    await page.settle();
    assert.match(page.el("server-line").textContent, /could not be searched/, "a hung search stayed loading");
  }
  { // History state poll re-arms; prioritize timeout fails the gathering line.
    const page = await serverSearchPage();
    page.serverSearch = async () => searchAnswer([], [searchedScope()]);
    const state = { channel_id: CHANNEL.id, server_mode: "full", mode: "full", settable: true, messages: 300,
      oldest_ms: Date.parse("2026-08-01T12:00:00Z"), walking: true, complete: false, cycle_pages: 3, queue_position: 0,
      now_ms: Date.now() };
    page.history.set(CHANNEL.id, state);
    await searchServer(page, "kestrel");
    await expandServer(page);
    await page.el("search-further").click(); await page.settle();
    page.historyHold = new Promise(() => {});
    page.expireTimers(SEARCH_FURTHER_POLL_MS); await page.settle();
    assert.ok(page.expireTimers(timeout) >= 1, "nothing bounded the history state");
    await page.settle();
    assert.match(page.el("search-scope").textContent, /gathering older history: .*did not answer within/);
    page.historyHold = null;
    const looks = page.historyCalls.length;
    page.expireTimers(SEARCH_FURTHER_POLL_MS); await page.settle();
    assert.ok(page.historyCalls.length > looks, "the history poll did not re-arm after a timeout");
  }
  {
    const page = await serverSearchPage();
    page.serverSearch = async () => searchAnswer([], [searchedScope()]);
    page.history.set(CHANNEL.id, { channel_id: CHANNEL.id, server_mode: "full", mode: "full", settable: true,
      messages: 300, oldest_ms: Date.parse("2026-08-01T12:00:00Z"), walking: true, complete: false,
      cycle_pages: 3, queue_position: 0, now_ms: Date.now() });
    await searchServer(page, "kestrel");
    await expandServer(page);
    page.historyHold = new Promise(() => {});
    void page.el("search-further").click(); await page.settle();
    assert.ok(page.expireTimers(timeout) >= 1, "nothing bounded prioritize");
    await page.settle();
    assert.match(page.el("search-scope").textContent, /gathering older history: .*did not answer within/);
  }
  { // Replies walk read; Stop-during-hung is the existing Stop case over the combined signal.
    const { page } = await repliesPage();
    await search(page, "engine");
    await page.settle();
    page.olderHold = searchHold();
    void repliesControl(page).click();
    await page.settle();
    assert.ok(page.expireTimers(timeout) >= 1, "nothing bounded the replies read");
    await page.settle(); await settleWalk(page);
    assert.equal(page.el("status").textContent, "Could not search further back — try again.");
    assert.match(repliesControl(page).textContent, /^Search replies before /);
  }
});

test("`#3217 vibe-talk-search-typing-again`: an ordinary resident list runs no full search inside the input event", async () => {
  const page = newPage();
  await signIn(page);
  // 150 rows is the phone's whole resident budget (`#2427`): the old over-200-rows
  // split never fired here, so every keystroke paid the full pass. The check is the
  // work itself, not a clock: the count the full pass writes, and the timer it waits on.
  await showDiscord(page, tallChannel(150));
  assert.equal(page.el("discord-log").children.length, 150);
  await page.el("search-toggle").click();
  assert.equal(page.el("search-field").hidden, false, "the field did not open at once");
  const field = page.el("search-field");
  const standing = new Set(page.timers.keys());
  const pending = () => [...page.timers].filter(([id, timer]) =>
    !standing.has(id) && timer.ms >= 150 && timer.ms <= 1000);
  field.value = "message 149";
  await field.dispatch("input");
  assert.equal(page.el("search-count").textContent, "",
    "the full search pass ran inside the input event");
  assert.equal(pending().length, 1, "the typing did not leave exactly one settled pass pending");
  // Later keys of the burst replace that pass rather than adding work.
  field.value = "message 14";
  await field.dispatch("input");
  assert.equal(page.el("search-count").textContent, "");
  assert.equal(pending().length, 1);
  // The pause lands the settled pass, with the count and the rows it owes.
  for (const [id, timer] of pending()) { page.timers.delete(id); timer.fn(); }
  await page.settle();
  assert.match(page.el("search-count").textContent, /of 150 loaded/,
    "the settled pass did not bring the search's count");
});

// --- `#3506 mobile-search-unread-only` (owner UI P0 179) --------------------------------

/** Open the bar if it's shut, then press Unread only. */
async function pressUnreadOnly(page) {
  if (page.el("search-field").hidden) await page.el("search-toggle").click();
  await page.el("search-unread-only").click();
  await page.settle();
}

/** The server's placed hits in the timeline, by id. */
const placedHitIds = (page) =>
  page.el("discord-log").children.filter((li) => li.getAttribute("data-server-hit")).map((li) => li.getAttribute("data-id"));

test("`#3506 mobile-search-unread-only`: with nothing typed the bar keeps only what's unread, and the words and Links narrow it further", async () => {
  const page = newPage();
  // Two dealt with, four waiting; a link on one waiting kestrel and one waiting message without it.
  for (const id of ["1", "4"]) page.dealtWith.add(id);
  await signIn(page);
  await showDiscord(page, [
    message({ id: "1", content: "a kestrel by the weir" }),
    message({ id: "2", content: "a kestrel again https://docs.example.com/k" }),
    message({ id: "3", content: "the notes https://docs.example.com/n" }),
    message({ id: "4", content: "an old note" }),
    message({ id: "5", content: "the kestrel is back" }),
    message({ id: "6", content: "lunch" }),
  ]);
  await page.el("search-toggle").click();
  await page.settle();
  const button = page.el("search-unread-only");
  assert.equal(button.hidden, false, "the open bar over the channel has no Unread only");
  assert.equal(button.getAttribute("aria-pressed"), "false");
  // Nothing typed: this is the unread listing itself, counted as words would count it.
  await pressUnreadOnly(page);
  assert.equal(button.getAttribute("aria-pressed"), "true");
  // Exact: "on" is inside "Unread only" itself, so a looser check passed with no state said.
  assert.equal(button.getAttribute("aria-label"), "Unread only: on. Press to show everything");
  assert.equal(button.getAttribute("title"),
    "Unread only: showing only what you haven't dealt with. Press to show everything.");
  assert.deepStrictEqual(matchedIds(page), ["2", "3", "5", "6"], "a read message stood, or an unread one went");
  assert.equal(page.el("search-count").textContent, "4 of 6 loaded");
  // An icon alone is forgotten (`#520`), so the press names where it landed.
  assert.equal(page.el("search-unread-chip").hidden, false);
  assert.equal(page.el("search-unread-chip").textContent, "Unread only");
  // The words AND with it, in either order: the read kestrel doesn't come back for matching.
  await search(page, "kestrel");
  await page.settle();
  assert.deepStrictEqual(matchedIds(page), ["2", "5"], "a typed search brought the read hit back");
  // And Links narrows what's left rather than replacing the toggle.
  await page.el("links-filter").click();
  await page.settle();
  assert.deepStrictEqual(matchedIds(page), ["2"], "Links and Unread only didn't both have to pass");
  await page.el("links-filter").click();
  await page.settle();
  // An emptied list says which filter emptied it, typed or not.
  await search(page, "weir");
  await page.settle();
  assert.deepStrictEqual(matchedIds(page), []);
  assert.equal(page.el("search-empty").textContent, "No unread messages loaded so far match that search.");
  // NEGATIVE CONTROL: the same words find the message once the toggle is off.
  await pressUnreadOnly(page);
  assert.deepStrictEqual(matchedIds(page), ["1"], "turning it off didn't give the read hit back");
  assert.equal(page.el("search-unread-chip").textContent, "Everything");
  // Marking a standing message Done takes it out of the unread listing at once.
  await search(page, "");
  await page.settle();
  await pressUnreadOnly(page);
  assert.deepStrictEqual(matchedIds(page), ["2", "3", "5", "6"]);
  await doneButton(rowWithId(page, "6")).click();
  await page.settle();
  assert.deepStrictEqual(matchedIds(page), ["2", "3", "5"], "a message just marked Done stayed unread-only");
  // Closing the bar takes it away with the rest: no list quietly missing everything read.
  await page.el("search-toggle").click();
  await page.settle();
  assert.equal(button.getAttribute("aria-pressed"), "false", "the toggle outlived its bar");
  assert.equal(button.hidden, true);
  await page.el("search-toggle").click();
  await page.settle();
  assert.deepStrictEqual(matchedIds(page), ["1", "2", "3", "4", "5", "6"],
    "reopening the bar found the toggle still choosing rows");
  // Over the call it isn't offered at all, as Whole threads isn't: a call turn has no read state.
  await cycleView(page);
  await page.settle();
  assert.equal(button.hidden, true, "Unread only stood over Documents");
  await cycleView(page);
  await page.settle();
  assert.equal(button.hidden, true, "Unread only stood over the call");
  // The markup and the sheet: a real toggle with the bar's square, Help naming it.
  assert.match(HTML_CODE, /<button id="search-unread-only" class="icon-button" type="button" aria-pressed="false" aria-label="Unread only"/);
  assert.match(cssBlock("#search-unread-only[aria-pressed=\"true\"]::before"), /var\(--accent\)/);
  assert.match(HTML_CODE, /<strong>Unread only\.<\/strong> The filled dot beside the lines/);
  // THE CONTROL: without the read test in the pass, the toggle filters nothing.
  const unwired = newPage(new Map(), await brokenModule([{ file: "src/view/channel/searchrows.ts",
    find: "      (!unread || rowUnread(row, id));",
    replace: "      true;" }]));
  for (const id of ["1", "4"]) unwired.dealtWith.add(id);
  await signIn(unwired);
  await showDiscord(unwired, [1, 2, 3, 4, 5, 6].map((n) => message({ id: String(n), content: `message ${n}` })));
  await pressUnreadOnly(unwired);
  assert.equal(matchedIds(unwired).length, 6, "the test cannot see Unread only take anything away");
});

test("`#3506 mobile-search-unread-only`: a Main root with unread replies stands, and the cards answer for their threads", async () => {
  const page = newPage();
  const data = threadData();
  page.threadingSupported = true;
  page.threads = data.threads;
  // Everything dealt with except the first thread's reply (202), which Main never draws.
  for (const id of ["200", "201", "203", "204"]) page.dealtWith.add(id);
  await signIn(page);
  await showDiscord(page, data.messages);
  await pickThread(page, "main");
  await page.settle();
  await pressUnreadOnly(page);
  assert.deepStrictEqual(matchedIds(page), ["201"],
    "a root whose replies are waiting was counted read, or a read root stood");

  // The cards: one thread read whole, one with a fresh answer under read replies.
  const { page: cards } = await unpackPage(null, ["703"]);
  await pressUnreadOnly(cards);
  assert.deepStrictEqual(shownCards(cards), ["spaces/A/threads/raw"],
    "a read thread's card stood, or the waiting thread's went");
  assert.equal(cards.el("search-count").textContent, "1 of 2 threads",
    "the cards weren't counted with nothing typed");
  // Unpacked, the block's rows answer for themselves: only the fresh answer stands.
  await cards.el("side-unpack").click();
  await cards.settle();
  const block = unpackRows(cards, "spaces/A/threads/raw")
    .filter((li) => li.getAttribute("data-unpack-run") === null && li.getAttribute("data-unpack-first") === null);
  assert.deepStrictEqual(block.filter((li) => !li.hasClass("search-hidden") && !li.hidden)
    .map((li) => (li.getAttribute("data-ids") || li.getAttribute("data-id"))), ["707"],
    "an unpacked read reply stood under Unread only");
  // Words only the read thread matches empty the cards, and the state says why.
  await search(cards, "sum");
  await cards.settle();
  assert.deepStrictEqual(shownCards(cards), []);
  assert.equal(cards.el("side-list-state").textContent, "No unread threads loaded so far match that search.");
  // NEGATIVE CONTROL: off again, the read thread is found by the same words.
  await pressUnreadOnly(cards);
  assert.deepStrictEqual(shownCards(cards).filter((id) => id.includes("/threads/")), ["spaces/A/threads/sum"]);
});

test("`#3506 mobile-search-unread-only`: the server's far hits obey it, and an answer that names no dismissals proves nothing", async () => {
  const page = await serverSearchPage();
  const read = message({ id: "150", content: "an old kestrel, dealt with", timestamp: "2026-08-02T09:00:00Z" });
  const waiting = message({ id: "151", content: "an old kestrel, waiting", timestamp: "2026-08-02T10:00:00Z" });
  const readTranscript = message({ id: "152", content: "a kestrel in a transcript, dealt with", timestamp: "2026-08-02T11:00:00Z" });
  const waitingTranscript = message({ id: "153", content: "a kestrel in a transcript, waiting", timestamp: "2026-08-02T12:00:00Z" });
  page.serverSearch = async () => searchAnswer([read, waiting],
    [searchedScope({ dismissed: ["150", "152"] })], { transcript_hits: [readTranscript, waitingTranscript] });
  await searchServer(page, "kestrel");
  assert.deepStrictEqual(placedHitIds(page), ["150", "151"], "the premise: both far hits stand");
  assert.equal(page.el("search-bucket-transcripts").textContent, "2 in Transcripts");
  // The page's own dismissal set never held 150 — its window is weeks newer — so this
  // can only be the server's marks doing the work.
  await pressUnreadOnly(page);
  assert.deepStrictEqual(placedHitIds(page), ["151"], "an old read hit stood as unread");
  assert.equal(page.el("search-bucket-transcripts").textContent, "1 in Transcripts",
    "a read transcript hit was still counted");
  // A Done on the far card itself takes it away, though the answer that brought it said waiting.
  await doneButton(page.el("discord-log").children.find((li) => li.getAttribute("data-id") === "151")).click();
  await page.settle();
  assert.deepStrictEqual(placedHitIds(page), [], "a far card just marked Done stayed");
  // An older server names no dismissals: its hits can't be proved unread, so none stand
  // under the toggle — and the same hit stands at once with it off, which is the control.
  const unproved = message({ id: "160", content: "an old heron", timestamp: "2026-08-02T09:00:00Z" });
  page.serverSearch = async () => searchAnswer([unproved], [searchedScope()]);
  await searchServer(page, "heron");
  assert.deepStrictEqual(placedHitIds(page), [], "a hit nobody proved unread stood under Unread only");
  await pressUnreadOnly(page);
  assert.deepStrictEqual(placedHitIds(page), ["160"], "the unproved hit didn't stand with the toggle off");
});

test("`#3506 mobile-search-unread-only`: another channel's hits aren't exempt", async () => {
  const page = await serverSearchPage();
  const held = page.messages.find((m) => m.id === "202");
  const readAway = { ...message({ id: "990", content: "a kestrel elsewhere, dealt with", timestamp: "2026-08-03T09:00:00Z" }),
    channel_id: "2220000000000000002" };
  const waitingAway = { ...message({ id: "991", content: "a kestrel elsewhere, waiting", timestamp: "2026-08-03T10:00:00Z" }),
    channel_id: "2220000000000000002" };
  page.serverSearch = async (path) => (path.startsWith("/api/v1/search?")
    ? searchAnswer([readAway, waitingAway, held], [searchedScope({ dismissed: [] }),
      searchedScope({ channel: { ...CHANNEL, id: "2220000000000000002", label: "ops" }, whole: true, expanding: false, dismissed: ["990"] })])
    : searchAnswer([held], [searchedScope({ dismissed: [] })]));
  await searchServer(page, "answer");
  await expandServer(page);
  await page.el("search-all-channels").setChecked(true);
  await page.settle();
  page.expireTimers(SERVER_SEARCH_DELAY_MS);
  await page.settle();
  assert.deepStrictEqual(placedHitIds(page), ["990", "991"], "the premise: both quoted hits stand");
  await pressUnreadOnly(page);
  assert.deepStrictEqual(placedHitIds(page), ["991"],
    "another channel's read hit stood because the card filters only judge this channel's");
});

test("`#3506 mobile-search-unread-only`: it composes with Pinned, whose messages and dates, and an emptied list names them", async () => {
  const page = newPage();
  const messages = authorChannel();
  for (const n of [2, 4, 8, 11]) page.pinned.set(String(n), storedPin(messages[n - 1], n));
  page.servePinsRevision = true;
  page.pinsRevision = 5;
  for (const id of ["8", "11"]) page.dealtWith.add(id);
  await signIn(page);
  await showDiscord(page, messages);
  await showPinned(page);
  assert.deepStrictEqual(matchedIds(page, "pinned-log"), ["2", "4", "8", "11"], "the premise: four pins");
  await pressUnreadOnly(page);
  assert.deepStrictEqual(matchedIds(page, "pinned-log"), ["2", "4"],
    "a dealt-with pin stood, or a waiting one went");
  assert.equal(page.el("search-count").textContent, "2 of 4 pinned");
  // Whose messages narrows the pins further: none of the waiting pins is the owner's, and the
  // sentence names both filters rather than leaving the reader to guess which one emptied it.
  await chooseAuthor(page, "mine");
  assert.deepStrictEqual(matchedIds(page, "pinned-log"), []);
  assert.equal(page.el("search-empty").textContent,
    "No unread pinned messages of yours in this channel.");
  await chooseAuthor(page, "theirs");
  assert.deepStrictEqual(matchedIds(page, "pinned-log"), ["2", "4"]);
  // Typed, the same list and the same filters: only the waiting deploy pin.
  await search(page, "deploy");
  await page.settle();
  assert.deepStrictEqual(matchedIds(page, "pinned-log"), ["4"]);
  await search(page, "step 8");
  await page.settle();
  assert.deepStrictEqual(matchedIds(page, "pinned-log"), []);
  assert.equal(page.el("search-empty").textContent,
    "No unread pinned messages from anyone else in this channel match that search.");
  // NEGATIVE CONTROL: off again, the dealt-with pin is found by the same words.
  await pressUnreadOnly(page);
  assert.deepStrictEqual(matchedIds(page, "pinned-log"), ["8"]);

  // Dates are terms, so they compose the same way: a window holding a read and a waiting
  // message leaves the waiting one, and a window holding only the read one says so.
  const dated = newPage();
  dated.dealtWith.add("1");
  await signIn(dated);
  await showDiscord(dated, [
    message({ id: "1", content: "kestrel, dealt with", timestamp: "2026-08-10T09:00:00Z" }),
    message({ id: "2", content: "kestrel, waiting", timestamp: "2026-08-18T09:00:00Z" }),
    message({ id: "3", content: "lunch", timestamp: "2026-08-18T10:00:00Z" }),
  ]);
  await pressUnreadOnly(dated);
  await search(dated, "kestrel after:2026-08-01");
  await dated.settle();
  assert.deepStrictEqual(matchedIds(dated), ["2"], "a date window brought the read hit back");
  await search(dated, "kestrel before:2026-08-15");
  await dated.settle();
  assert.deepStrictEqual(matchedIds(dated), []);
  assert.equal(dated.el("search-empty").textContent,
    "No unread messages loaded so far match that search.");
});

test("`#3506 mobile-search-unread-only`: over the cards, Links empties them in the toggle's words and whose messages keeps its own explanation", async () => {
  const { page } = await unpackPage(null, ["703"]);
  await pressUnreadOnly(page);
  assert.deepStrictEqual(shownCards(page), ["spaces/A/threads/raw"], "the premise: one waiting card");
  // No thread here holds a link, so Links beside the toggle empties the cards.
  await page.el("links-filter").click();
  await page.settle();
  assert.deepStrictEqual(shownCards(page), []);
  assert.equal(page.el("side-list-state").textContent,
    "No unread threads with a link among the threads loaded so far.");
  await page.el("links-filter").click();
  await page.settle();
  assert.deepStrictEqual(shownCards(page), ["spaces/A/threads/raw"]);
  // In the Threads view whose messages hides every card whatever its read state, so blaming
  // Unread only for that would be false: the author filter's own explanation stays.
  await page.el("channel-view-threads").click();
  await page.settle();
  await chooseAuthor(page, "mine");
  assert.equal(page.el("search-empty").textContent,
    "This is a list of threads, and who wrote what is in their messages — open a thread to see it.");
});

test("`#3506 mobile-search-unread-only`: a deselected bucket chip isn't blamed on the toggle, and an Undo brings a far card back", async () => {
  const page = await serverSearchPage();
  const read = message({ id: "150", content: "an old answer, dealt with", timestamp: "2026-08-02T09:00:00Z" });
  const waiting = message({ id: "151", content: "an old answer, waiting", timestamp: "2026-08-02T10:00:00Z" });
  // The server's marks follow what this page does, as the real one's do.
  let dismissed = ["150"];
  page.serverSearch = async () => searchAnswer([read, waiting], [searchedScope({ dismissed })]);
  await searchServer(page, "answer");
  await pressUnreadOnly(page);
  page.expireTimers(SERVER_SEARCH_DELAY_MS);
  await page.settle();
  assert.deepStrictEqual(placedHitIds(page), ["151"], "the premise: the waiting far hit stands");
  const chip = page.el("search-bucket-main");
  assert.equal(chip.hidden, false, "the main chip isn't standing");
  // Turn the chip holding the loaded rows off. Rows the filters chose are standing behind a
  // chip that says how many it holds, so no sentence claims nothing unread matched.
  await chip.click();
  await page.settle();
  assert.equal(chip.getAttribute("aria-pressed"), "false");
  assert.equal(page.el("search-empty").hidden, true,
    `a deselected chip was blamed on Unread only: ${page.el("search-empty").textContent}`);
  await chip.click();
  await page.settle();
  assert.deepStrictEqual(placedHitIds(page), ["151"]);

  // Done on the far card, then a fresh answer that names it dismissed, then the Undo beside
  // it. The page's own set can't tell a message put back here from one it never met, so this
  // is the read ledger outranking the answer's marks.
  await doneButton(page.el("discord-log").children.find((li) => li.getAttribute("data-id") === "151")).click();
  await page.settle();
  assert.deepStrictEqual(placedHitIds(page), [], "a far card just marked Done stayed");
  dismissed = ["150", "151"];
  await pressUnreadOnly(page);
  await pressUnreadOnly(page);
  page.expireTimers(SERVER_SEARCH_DELAY_MS);
  await page.settle();
  assert.deepStrictEqual(placedHitIds(page), [], "the premise: the answer names it dismissed");
  assert.equal(page.el("undo-dismiss").hidden, false, "the Done offers no Undo");
  await page.el("undo-dismiss").click();
  await page.settle();
  assert.deepStrictEqual(placedHitIds(page), ["151"],
    "the Undo couldn't bring the far card back until a new search ran");
});

test("`#3506 mobile-search-unread-only`: the bar's regimes name themselves, and the chrome under it is priced once", () => {
  // One place decides each threshold, from the column the bar stands in. The head room used to
  // restate the hang as a 401px window query, so moving the hang left a band paying for the bar
  // twice, and the count hid by window until a dragged 300px column in a 1000px window wrapped
  // the X onto a third row. No window query decides any of the bar's shape now.
  assert.equal(sourceConstant("SEARCH_ROWS_UNDER_PX"), 720);
  assert.equal(sourceConstant("SEARCH_HUNG_AT_PX"), 410);
  assert.equal(sourceConstant("SEARCH_TIGHT_AT_PX"), 380);
  assert.equal(sourceConstant("SEARCH_CRAMPED_AT_PX"), 340);
  assert.equal(sourceConstant("SEARCH_NARROWEST_AT_PX"), 290);
  assert.match(PAGE_CODE, /measureSearchRoom[\s\S]*?channel-freshness-anchor/,
    "nothing measures the column the bar stands in");
  assert.match(PAGE_CODE, /new ResizeObserver\(\(\) => measureSearchRoom\(\)\)\.observe\(el\("channel-freshness-anchor"\)\)/,
    "a dragged split or a turned tablet wouldn't change the bar's shape");
  // The stack: each piece of chrome names its own room, and the rules that
  // place what's under it sum those rooms and nothing else. The bar's
  // extra height requires Labels, because the call's bar never takes rows
  // and three rules used to price a second row over it anyway.
  assert.ok(CSS.includes("#screen-main[data-search-rows][data-labels] :is(#scroll-area"),
    "the two-row room doesn't require the labels that cause it");
  assert.ok(CSS.includes("--search-bar-extra: calc(2 * var(--toggle-hit) + 11px - var(--search-bar) + var(--search-count-line));"),
    "the long count's line isn't in the bar's room");
  assert.ok(CSS.includes('[data-link-kinds="chips"]'),
    "the Links menu is priced as one row whatever it draws");
  const bucket = cssBlock("#search-bucket-row:not([hidden])");
  assert.match(bucket, /--search-bar-extra\) \+ var\(--search-kinds-room\) \+ var\(--search-disc-room\)/,
    "the bucket panel doesn't stand under the whole stack");
  const head = cssBlock("#screen-main[data-searching] #scroll-area");
  assert.match(head, /padding-top:/, "the bar's head room went");
  assert.equal(head.match(/calc\(var\(--float-line\)[^;]+/g)?.length, 2,
    "the head padding and the scroll padding aren't the same room");
  // Over the thread list the discs stay in the bar: the hung rules exclude
  // the list, so they can't meet that heading however tall it stands.
  for (const id of ["search-unread-only", "search-entire-threads"]) {
    assert.ok(CSS.includes(`:not([data-columns="list"])[data-searching] #${id}`),
      `${id} can hang over the thread list's heading`);
  }
  assert.doesNotMatch(CSS, /@media \(min-width: 401px\)/,
    "a width query is restating a regime the column already names");
  assert.doesNotMatch(CSS, /@media \(max-width: (340|380|410|414|480)px\)[^}]*\{[^}]*(search-count|search-bucket|author-filter|search-unread)/,
    "a window query decides the bar's shape again, so two columns can't follow it");
  // Exact state in the page's own words, off and on.
  assert.match(PAGE_CODE, /"Unread only: on\. Press to show everything"/);
  assert.match(PAGE_CODE, /"Unread only: show only what you haven't dealt with\."/);
});
