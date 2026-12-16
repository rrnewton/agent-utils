// Tests for web/src/present/rows/ on its own: the module built as the page build builds it and held
// directly, with no page around it (`#624 voice-page-modularity`). The page's behaviour over the same
// module, as its rows draw it, is tested in ../page/rows.mjs and its neighbours.

import { test } from "node:test";
import assert from "node:assert/strict";

import { moduleForTests } from "../../../web/build.mjs";

/** How the page words and arranges its rows of messages (web/src/present/rows). */
const ROWS = await moduleForTests("src/present/rows/index.ts");

test("`#624 voice-page-modularity`: what a fold hides, and the lines for gaps and runs, from the module alone", () => {
  const { elisionLabel, gapWords, foldedRunText, foldedRunHeadText, readRunTailText, cardGapWords, lineLabel } = ROWS;
  assert.deepStrictEqual([elisionLabel({ words: 9, chars: 54 }), elisionLabel({ words: 243, chars: 1400 }),
    elisionLabel({ words: 1, chars: 400 })], ["", "(~240 more words)", "(~400 more characters)"]);
  assert.equal(gapWords(1), "… 1 unmatched message …");
  // Each side of the dot held together by no-break spaces, and a word joiner after the range's dash.
  assert.equal(foldedRunText(12, 0, "Oct 3 – 5"),
    "…\u00a012\u00a0folded\u00a0messages\u00a0· Oct\u00a03\u00a0–\u2060\u00a05\u00a0…");
  assert.equal(lineLabel(foldedRunText(12, 0, "Oct 3 – 5")), "12 folded messages · Oct 3 – 5");
  assert.equal(cardGapWords(3, 2, false, true), "… at least 3 unmatched messages in 2 threads …");
  // `#2691`: the one fold wording — how many folded, how many of them unread where any are,
  // and no "unread" clause at none. It never calls folded messages read.
  assert.equal(foldedRunText(20, 5), "… 20 folded messages, 5 unread …");
  assert.equal(foldedRunText(5), "… 5 folded messages …");
  assert.equal(foldedRunText(1, 1), "… 1 folded message, 1 unread …");
  // #1850: a run holding pins names them; without pins the words are unchanged.
  assert.equal(foldedRunText(5, 0, "", 1), "… 5 folded messages, 1 pinned …");
  assert.equal(foldedRunText(5, 0, "", 2), "… 5 folded messages, 2 pinned …");
  assert.equal(lineLabel(foldedRunText(5, 0, "", 2)), "5 folded messages, 2 pinned");
  // #1854: the pinned words are the target itself, so the sentence splits around them.
  assert.equal(foldedRunHeadText(5), "…\u00a05\u00a0folded\u00a0messages,");
  assert.equal(foldedRunHeadText(1), "…\u00a01\u00a0folded\u00a0message,");
  assert.equal(foldedRunHeadText(5, 2), "…\u00a05\u00a0folded\u00a0messages,\u00a02\u00a0unread,");
  assert.equal(readRunTailText(), "…");
  assert.equal(readRunTailText("Jan 5, Mon"), "\u00b7\u00a0Jan\u00a05,\u00a0Mon\u00a0…");
});

test("`#624 voice-page-modularity`: the Undo chip's words and a reaction's face, from the module alone", () => {
  const { undoName, undoLabel, UNDO_NAME_CHARS, reactionKey, reactionText } = ROWS;
  assert.equal(undoName("  two words  "), "two words");
  assert.equal(undoName("x".repeat(UNDO_NAME_CHARS + 5)), `${"x".repeat(UNDO_NAME_CHARS)}…`);
  assert.deepStrictEqual([undoLabel(null), undoLabel({ name: "Ship it", messages: [1] }), undoLabel({ messages: [1, 2] })],
    ["Undo", "Undo “Ship it”", "Undo Done (2)"]);
  assert.deepStrictEqual([reactionKey({ emoji: "👍" }), reactionKey({ emoji: "party", custom: true, custom_id: "9" })], ["u:👍", "c:9"]);
  assert.deepStrictEqual([reactionText({ emoji: "👍" }), reactionText({ emoji: "party", custom: true })], ["👍", ":party:"]);
});

test("`#624 voice-page-modularity`: the fold model lays a text out and counts what a fold hides at each width, from the module alone", () => {
  const { foldPieces, foldShows, elisionLabels, FOLD_WIDTHS_EM, forgetElisionCounts } = ROWS;
  const text = Array(200).fill("nnnnn").join(" ");
  const laid = foldPieces(text);
  assert.equal(laid.words, 200);
  assert.equal(laid.chars, 1000);
  // More lines shown, more words shown; a wider line, more words shown.
  const at = (width, lines) => foldShows(laid, width, lines).words;
  assert.ok(at(28.5, 3) < at(28.5, 8) && at(28.5, 3) < at(45, 3));
  const labels = elisionLabels(text, 3);
  assert.equal(labels.length, FOLD_WIDTHS_EM.length);
  assert.match(labels[0], /^\(~\d+ more words\)$/);
  assert.equal(elisionLabels(text, 3), labels, "a count held for the same text and lines was made again");
  forgetElisionCounts();
  assert.notEqual(elisionLabels(text, 3), labels, "a forgotten count was still held");
  assert.deepStrictEqual([...elisionLabels(null, 3)], FOLD_WIDTHS_EM.map(() => ""));
  // A table's words are a block drawn whole: shown, all of them, when it starts inside the shown lines.
  assert.deepStrictEqual(foldShows(foldPieces([["w", "a b c"]]), 28.5, 3), { words: 3, chars: 3 });
});

test("`#624 voice-page-modularity`: which messages are drawn as one row, from the module alone", () => {
  const { joinsGroup, isNoise, GLOM_WINDOW_MS } = ROWS;
  const at = (ms) => new Date(Date.UTC(2026, 9, 12, 12, 0, 0) + ms).toISOString();
  const first = { id: "1", author_id: "a", timestamp: at(0), content: "half" };
  const second = { id: "2", author_id: "a", timestamp: at(GLOM_WINDOW_MS), content: "of it" };
  assert.equal(joinsGroup(first, second, true), true);
  assert.equal(joinsGroup(first, second, false), false, "joined with combining turned off");
  assert.equal(joinsGroup(first, { ...second, timestamp: at(GLOM_WINDOW_MS + 1) }, true), false);
  assert.equal(joinsGroup(first, { ...second, author_id: "b" }, true), false);
  assert.equal(joinsGroup(first, { ...second, timestamp: "" }, true), false, "joined on no evidence of when");
  assert.equal(joinsGroup({ ...first, noise: true }, second, true), false, "a placeholder joined its answer");
  assert.equal(joinsGroup(null, second, true), false);
  // `#1557 discord-split-merge-regression`: a Discord split chunk arrives as its own potential
  // root (is_root, no replies yet, thread id its own id); two of those are one post, while a
  // chunk that has since gained a reply heads a real thread and joins nothing.
  const chunk = (id, ms, replies = 0) => ({ id, author_id: "a", timestamp: at(ms), content: "half",
    thread: { id, root_message_id: id, is_root: true, reply_count: replies, reply_count_exact: false } });
  assert.equal(joinsGroup(chunk("10", 0), chunk("11", 1000), true), true, "two Discord split chunks stayed apart");
  assert.equal(joinsGroup(chunk("10", 0), chunk("11", 1000, 1), true), false, "a chunk with a reply joined the row above");
  assert.equal(joinsGroup(chunk("10", 0, 1), chunk("11", 1000), true), false, "a plain chunk joined under a thread head");
  // ...and a root with replies still heads a row its own thread's replies join (`#463`).
  const headed = { id: "20", author_id: "a", timestamp: at(0),
    thread: { id: "T", root_message_id: "20", is_root: true, reply_count: 2, reply_count_exact: true } };
  const inThread = { id: "21", author_id: "a", timestamp: at(1000),
    thread: { id: "T", root_message_id: "20", is_root: false, reply_count: null, reply_count_exact: false } };
  assert.equal(joinsGroup(headed, inThread, true), true, "a thread's reply no longer joins its root's row");
  assert.deepStrictEqual([isNoise({ noise: true }), isNoise({}), isNoise(null)], [true, false, false]);
});

test("`#624 voice-page-modularity`: runs of read messages, and the ones the reader opened, from the module alone", () => {
  const { createReadRuns, READ_RUN_MIN_ROWS } = ROWS;
  assert.equal(READ_RUN_MIN_ROWS, 2);
  const runs = createReadRuns();
  // Rows a, b, c read; d unread; e, f read; g last. Each row stands for its own id.
  const rows = ["a", "b", "c", "d", "e", "f", "g"];
  const read = new Set(["a", "b", "c", "e", "f", "g"]);
  const plan = () => runs.plan(rows, "k", (row) => read.has(row), (row) => [row]);
  const roles = (placed) => rows.map((row) => (placed.get(row) || { role: "-" }).role.slice(0, 1)).join("");
  // The last row never joins, so e and f are a run of two and g stands alone.
  assert.equal(roles(plan()), "hmm-hm-");
  assert.equal(plan().get("a").count, 3);
  runs.open("k", ["b"]);
  assert.equal(roles(plan()), "----hm-", "an opened run collapsed");
  assert.deepStrictEqual([...runs.opened("k")].sort(), ["a", "b", "c"], "what joined an opened run was not remembered");
  runs.close("k", ["a", "b", "c"]);
  assert.equal(roles(plan()), "hmm-hm-");
  runs.open("k", ["e"]);
  runs.forget("k");
  assert.equal(runs.opened("k"), undefined);
  // One folded away by hand collapses on its own, even last.
  assert.equal(roles(runs.plan(rows, "k", (row) => read.has(row), (row) => [row], new Set(["g"]))), "hmm-hmm");
  runs.open("k", ["a"]);
  runs.clear();
  assert.equal(runs.opened("k"), undefined);
});

test("`#2691`: a hand-folded run of unread rows counts them unread, from the module alone", () => {
  const { createReadRuns, foldedRunText } = ROWS;
  const runs = createReadRuns();
  // u1..u3 unread and unarchived, folded by hand (Shift+O); r1 read. Each row is its own id.
  const rows = ["u1", "u2", "u3", "r1"];
  const read = new Set(["r1"]);
  const forced = new Set(["u1", "u2", "u3"]);
  const placed = runs.plan(rows, "manual", (row) => read.has(row) || forced.has(row), (row) => [row], forced,
    () => false, (row) => (read.has(row) ? 0 : 1));
  const head = placed.get("u1");
  assert.equal(head.role, "head");
  assert.equal(head.count, 3);
  // The bug this fixes: the line called these "3 read messages". It must say "3 unread",
  // and a run of read rows carries no unread clause at all.
  assert.equal(foldedRunText(head.count, head.unread), "… 3 folded messages, 3 unread …");
  const readPlaced = runs.plan(["r1", "r2", "tail"], "readrun", () => true, (row) => [row], new Set(),
    () => false, () => 0);
  assert.equal(foldedRunText(readPlaced.get("r1").count, readPlaced.get("r1").unread), "… 2 folded messages …");
});

test("fold incremental expansion: peeling 5 from either edge shrinks the run and drops the peel at under 10", () => {
  const { createReadRuns, READ_RUN_PEEL_MIN, READ_RUN_PEEL_SIZE } = ROWS;
  assert.equal(READ_RUN_PEEL_SIZE, 5);
  assert.equal(READ_RUN_PEEL_MIN, 10);
  const runs = createReadRuns();
  // 74 read rows plus one unread tail row (the last row never joins a run).
  const rows = Array.from({ length: 75 }, (_, at) => `m${at}`);
  const read = new Set(rows.slice(0, 74));
  const plan = () => runs.plan(rows, "peel", (row) => read.has(row), (row) => [row]);
  const headOf = (placed) => rows.find((row) => (placed.get(row) || {}).role === "head");
  const countOf = (placed) => placed.get(headOf(placed)).count;
  const visible = (placed) => rows.filter((row) => !placed.has(row));
  assert.equal(countOf(plan()), 74);
  // Peel the first 5, then the last 5, repeatedly: 74 -> 69 -> 64 -> ... -> 9.
  const peelEdge = (edge) => {
    const placed = plan();
    const folded = rows.filter((row) => placed.has(row));
    const take = edge === "first" ? folded.slice(0, READ_RUN_PEEL_SIZE) : folded.slice(-READ_RUN_PEEL_SIZE);
    runs.peel("peel", take);
    return take;
  };
  assert.deepStrictEqual(peelEdge("first"), ["m0", "m1", "m2", "m3", "m4"]);
  assert.equal(countOf(plan()), 69);
  assert.deepStrictEqual(visible(plan()).slice(0, 5), ["m0", "m1", "m2", "m3", "m4"]);
  assert.deepStrictEqual(peelEdge("last"), ["m69", "m70", "m71", "m72", "m73"]);
  assert.equal(countOf(plan()), 64);
  for (const want of [59, 54, 49, 44, 39, 34, 29, 24, 19, 14, 9]) {
    peelEdge("first");
    assert.equal(countOf(plan()), want);
  }
  // Under the peel minimum the run is still folded as one line; opening it reveals the rest.
  assert.ok(countOf(plan()) < READ_RUN_PEEL_MIN);
  runs.open("peel", rows.filter((row) => plan().has(row)));
  assert.equal(plan().size, 0, "the whole-line open left part of the run folded");
});

test("`#624 voice-page-modularity`: a card's lines by the server's proxy, and a thread's facts, from the module alone", () => {
  const { wrapCardLine, cardProxyLines, proxyLinesOf, foldedCardText, firstLineOf, snippetLineOf, titleLineOf, threadChoice, threadFacts, CARD_LINE_CHARS } = ROWS;
  // `#1814`: a title skips a leading quote block, as the server's `title_line` does.
  assert.equal(titleLineOf("> Not Started: x\n> quoted\nPROVENANCE THREAD 2026-11-17 TRY2"), "PROVENANCE THREAD 2026-11-17 TRY2");
  assert.equal(titleLineOf("> Only a quote\n> second"), "Only a quote");
  assert.equal(titleLineOf("Plain title\n> quoted later"), "Plain title");
  assert.equal(titleLineOf("\n \n"), "");
  // `#3222`: a snippet's line whole, with the speaker tag gone. The owner's
  // example was "herdr-chat-bridge: [devbig449 hermit …" in a box mostly
  // whitespace, cut at 38 characters in code.
  const long = "The migration finished and every worker kept its place, so the queue drained by morning without a restart.";
  assert.equal(snippetLineOf(`[devbig449 hermit] ${long}\nsecond line`), long);
  assert.equal(snippetLineOf(`[from au030-coord via agentctl · reply: agentctl send x] [opus 5] ${long}`), long);
  assert.equal(snippetLineOf(`> quoted ask\n[galaxy] ${long}`), long);
  assert.equal(snippetLineOf("[not a tag because nothing follows it]"), "[not a tag because nothing follows it]");
  assert.equal(snippetLineOf(`[${"x".repeat(90)}] ${long}`), `[${"x".repeat(90)}] ${long}`,
    "a bracketed sentence was taken for a tag");
  assert.ok(snippetLineOf(long).length > 100, "the snippet counts characters again");
  assert.equal(CARD_LINE_CHARS, 36);
  assert.deepStrictEqual(wrapCardLine("x".repeat(73)).map(({ text, cut }) => [text.length, cut]), [[36, true], [36, true], [1, false]]);
  assert.equal(cardProxyLines(proxyLinesOf("one\n\n  two   words  \n")), 2);
  assert.equal(foldedCardText(" a  b \n\n c "), "a b\nc");
  assert.deepStrictEqual([firstLineOf("\n  first line \nsecond", 40), firstLineOf("abcdef", 4)], ["first line", "abc…"]);
  const choice = threadChoice(7, { id: "7", reply_count: 3, updated_at: new Date(Date.now() - 5 * 60e3).toISOString(),
    root: { id: "r", timestamp: new Date(Date.now() - 3600e3).toISOString() } });
  assert.deepStrictEqual([choice.id, choice.count, choice.root.id], ["7", 3, "r"]);
  assert.equal(threadFacts(choice), "5m · 3");
  assert.equal(threadFacts({ ...choice, count: 0 }), "5m", "a count of nought was printed");
});

test("`#2812 vibe-talk-thread-card-bound-agent`: a thread's binding by key presence, its sentence and its marker words", () => {
  const { threadChoice, bindingSentence, bindingText, bindingKey, cardBindingOf, validCardAgentName } = ROWS;
  const pinned = { agent: "fake-agent", state: "pinned", source: "root" };
  const summary = (binding) => ({ id: "7", reply_count: 1, updated_at: "2026-10-01T00:00:00Z", binding,
    root: { id: "r", timestamp: "2026-10-01T00:00:00Z", thread: { id: "7", is_root: true, binding: { agent: "stale-agent", state: "live", source: "bridge" } } } });
  // The summary's key wins, null included: computed-none never falls through to a held mirror.
  assert.deepStrictEqual(threadChoice(7, summary(pinned)).binding,
    { agent: "fake-agent", state: "pinned", source: "root", supersededBy: null });
  assert.equal(threadChoice(7, summary(null)).binding, null);
  // No summary key: the root record's binding stands; a root with no filed name still binds.
  const rootOnly = threadChoice(7, null, { id: "r", timestamp: "2026-10-01T00:00:00Z",
    thread: { id: "7", is_root: true, binding: pinned } });
  assert.equal(rootOnly.binding.agent, "fake-agent");
  assert.equal(threadChoice(7, null, { id: "r", timestamp: "2026-10-01T00:00:00Z" }).binding, null);
  // Malformed values derive to none, never to a guess.
  for (const bad of [{ agent: "Bad Name", state: "pinned", source: "root" },
    { agent: "archive", state: "pinned", source: "root" },
    { agent: "fake-agent", state: "live-ish", source: "root" },
    { agent: "fake-agent", state: "pinned", source: "page" }, "pinned", 7]) {
    assert.equal(cardBindingOf(bad), null, JSON.stringify(bad));
  }
  assert.deepStrictEqual([validCardAgentName("fake-agent"), validCardAgentName("archive"), validCardAgentName("a".repeat(33))],
    [true, false, false]);
  // Sentences: pinned never claims live; superseded says who took over, by source.
  assert.equal(bindingSentence({ agent: "fake-agent", state: "pinned", source: "root", supersededBy: null }),
    "Pinned to @fake-agent when this thread started; live status comes later");
  assert.equal(bindingSentence({ agent: "fake-agent", state: "live", source: "bridge", supersededBy: null }),
    "Bound to @fake-agent; the binding is live");
  assert.equal(bindingSentence({ agent: "fake-agent", state: "superseded", source: "root", supersededBy: "9" }),
    "Pinned to @fake-agent when this thread started; a newer thread pinned @fake-agent later");
  assert.equal(bindingSentence({ agent: "fake-agent", state: "superseded", source: "bridge", supersededBy: "9" }),
    "Was bound to @fake-agent; a newer thread took over");
  assert.equal(bindingSentence({ agent: "fake-agent", state: "ended", source: "bridge", supersededBy: null }),
    "Was bound to @fake-agent; the binding ended");
  // Marker words: middle truncation keeps the tail; unconfirmed carries its `?` inside the budget.
  assert.equal(bindingText({ agent: "fake-agent", state: "pinned", source: "root", supersededBy: null }), "@fake-agent");
  assert.equal(bindingText({ agent: "fake-agent", state: "unconfirmed", source: "bridge", supersededBy: null }), "@fake-agent?");
  const long = bindingText({ agent: "a-very-long-agent-name-0123456789", state: "pinned", source: "root", supersededBy: null });
  assert.equal(long.length, 24, long);
  assert.ok(long.startsWith("@a-very-lo") && long.endsWith("0123456789"), long);
  const longQ = bindingText({ agent: "a-very-long-agent-name-0123456789", state: "unconfirmed", source: "bridge", supersededBy: null });
  assert.equal(longQ.length, 24, longQ);
  assert.ok(longQ.endsWith("?"), longQ);
  assert.equal(bindingKey(null), "");
  assert.equal(bindingKey({ agent: "fake-agent", state: "superseded", source: "root", supersededBy: "9" }), "superseded:fake-agent:9");
});

test("`#624 voice-page-modularity`: a new thread's colour stands clear of its neighbours, and a message's text, from the module alone", () => {
  const { hueApart, spreadThreadHue, newestThreadHues, THREAD_HUE_APART, THREAD_HUE_BESIDE, rawTextOf, renderedHtmlOf, messageLook, BLANK_TEXT } = ROWS;
  assert.deepStrictEqual([hueApart(10, 350), hueApart(0, 180), hueApart(90, 90)], [20, 180, 0]);
  // The widest arc's middle when it clears; else the re-roll, which does.
  assert.equal(spreadThreadHue(200, [0, 100], { near: [0], beside: [100] }), 200);
  const rolled = spreadThreadHue(20, [0, 120, 240], { near: [0, 120, 240], beside: [0] });
  assert.ok(hueApart(rolled, 0) >= THREAD_HUE_BESIDE && [120, 240].every((hue) => hueApart(rolled, hue) >= THREAD_HUE_APART), `${rolled}`);
  assert.deepStrictEqual(Object.keys(newestThreadHues([["a", [1, 10]], ["b", [2, 30]], ["c", [3, 20]]], 2)), ["b", "c"]);
  assert.deepStrictEqual([rawTextOf({ content: null }), rawTextOf({ content: "x" }), renderedHtmlOf({}), renderedHtmlOf({ content_html: "<p>x</p>" })],
    ["", "x", "", "<p>x</p>"]);
  assert.equal(messageLook({ id: 9, content: "abc", content_html: "<p>abc</p>" }), "9|3:10||null");
  assert.ok(BLANK_TEXT.test(" ​\n") && !BLANK_TEXT.test(" x "));
});

test("`#624 voice-page-modularity`: a row's text, last edit and reactions over the messages it stands for, from the module alone", () => {
  const { combinedContent, rowEdited, editedDrawn, rowReactions, reactionsDrawn } = ROWS;
  assert.equal(combinedContent([{ content: "one" }, { content: null }, { content: "three" }]), "one\n\nthree");
  assert.equal(rowEdited([{}, {}]), null);
  assert.deepStrictEqual(rowEdited([{ edited_timestamp: "garbage" }]), { at: null });
  assert.equal(rowEdited([{ edited_timestamp: "2026-10-01T00:00:00Z" }, { edited_timestamp: "2026-10-03T00:00:00Z" }]).at.toISOString(),
    "2026-10-03T00:00:00.000Z");
  assert.deepStrictEqual([editedDrawn({}), editedDrawn({ edited_timestamp: "t" })], [null, "t"]);
  const tallies = rowReactions([
    { reactions: [{ emoji: "👍", count: 2 }, { emoji: "party", custom: true, custom_id: "9", count: 1, owner_reacted: true }] },
    { reactions: [{ emoji: "👍", count: 1, owner_reacted: true }, { emoji: "", count: 3 }, { emoji: "x", count: 0 }] },
  ]);
  assert.deepStrictEqual(tallies, [{ emoji: "👍", custom: false, count: 3, own: true }, { emoji: "party", custom: true, count: 1, own: true }]);
  assert.deepStrictEqual(reactionsDrawn({ reactions: [{ emoji: "party", custom: true, count: 2 }] }), [[":party:", 2, false]]);
});

test("`#624 voice-page-modularity`: a quoted stretch as the head of a reply, from the module alone", () => {
  const { quoteBlock, QUOTE_MAX_CHARS } = ROWS;
  assert.equal(quoteBlock("  one  \r\n\n\n\ntwo\t three "), "> one\n>\n> two three\n\n");
  assert.equal(quoteBlock(" \n "), "");
  const long = quoteBlock(`${"word ".repeat(400)}`);
  const said = long.slice(2, -2);
  assert.ok(said.length <= QUOTE_MAX_CHARS && said.endsWith("word…"), "a long quote was not cut at a word with an ellipsis");
});

test("`#1819 vibe-talk-thread-button-shows-slug`: a filed thread slug is two to four hyphenated words, from the module alone", () => {
  const { validThreadSlug, filedThreadSlug, MAX_THREAD_SLUG_CHARS } = ROWS;
  assert.equal(MAX_THREAD_SLUG_CHARS, 40);
  assert.deepStrictEqual(
    ["my-thread-slug", "runner-wedged", "a1-b2", "one-two-three-four"].map(validThreadSlug),
    [true, true, true, true]);
  assert.deepStrictEqual(
    ["single", "one-two-three-four-five", "Has-Caps", "has--gap", "-lead", "trail-", "has_under", "", "  ", null, 7,
      "a".repeat(41)].map(validThreadSlug),
    [false, false, false, false, false, false, false, false, false, false, false, false]);
  // The first valid name wins; an invalid filed name is no slug, never patched into shape.
  assert.equal(filedThreadSlug("Not A Slug", "runner-wedged"), "runner-wedged");
  assert.equal(filedThreadSlug(null, undefined, "  my-thread-slug  "), "my-thread-slug");
  assert.equal(filedThreadSlug("nope", null), "");
});

test("`#624 voice-page-modularity`: what replies are called, from the module alone", () => {
  const { countOf, replyMarkerName } = ROWS;
  assert.deepStrictEqual([countOf(1), countOf(3)], ["1 reply", "3 replies"]);
  assert.deepStrictEqual([replyMarkerName(1, false), replyMarkerName(5, false), replyMarkerName(5, true)],
    ["Gather the reply to this message under it", "Gather its 5 replies under it", "Show replies in time order"]);
});

test("`#624 voice-page-modularity`: Main's messages cut into the runs before each card, from the module alone", () => {
  const { mainRunsAmong } = ROWS;
  const at = (minute) => ({ id: String(minute), timestamp: new Date(Date.UTC(2026, 9, 12, 12, minute)).toISOString() });
  const cards = [Date.UTC(2026, 9, 12, 12, 10), Date.UTC(2026, 9, 12, 12, 20)];
  assert.deepStrictEqual(mainRunsAmong([at(1), at(10), at(15), at(30)], cards).map((run) => run.map(({ id }) => id)),
    [["1"], ["10", "15"], ["30"]]);
  assert.deepStrictEqual(mainRunsAmong([], []), [[]]);
});

test("`#728 vt-quote-read-threshold`: how much of a message a reply's opening quote covers, and whether the reply marks it read", () => {
  const { quotedHead, quoteShare, quoteMarksRead, quoteBlock } = ROWS;
  assert.equal(quotedHead("> one line\n> two\n\nthe answer"), "one line two");
  assert.equal(quotedHead(">\n> after a blank\nanswer"), "after a blank");
  assert.equal(quotedHead("no quote\n> later"), "", "a quote further down is not the reply's opening quote");
  assert.equal(quotedHead(`${quoteBlock(`${"word ".repeat(400)}`)}answer`).endsWith("…"), false, "a cut quote's … was counted");
  const whole = "a".repeat(95) + " " + "b".repeat(4);
  assert.equal(quoteShare("> bbbb\n\nok", whole), 0.04);
  assert.equal(quoteShare("> anything\n\nok", "   "), null, "a message with no words was covered");
  assert.equal(quoteShare("no quote", whole), null);
  assert.equal(quoteShare(`> ${whole} and more\n\nok`, whole), 1, "a share past the whole is the whole");
  assert.equal(quoteShare(">   spaced \n>  out\n\nok", "spaced out entirely"), "spaced out".length / "spaced out entirely".length,
    "white space was counted as written rather than as words");
  assert.equal(quoteMarksRead(null, 5), true, "a reply quoting nothing left its message unread");
  assert.equal(quoteMarksRead(0.04, 5), false);
  assert.equal(quoteMarksRead(0.05, 5), true, "a quote of exactly the share left its message unread");
  assert.equal(quoteMarksRead(0, 0), true, "at 0% a reply left its message unread");
});

test("mark read on reply: each choice holds a reply back on its own, for long and short messages alike", () => {
  const { quotePosition, replyShouldMarkRead, quoteShare } = ROWS;
  const base = { enabled: true, quoteGuard: false, foldGuard: true, inFold: false, markNonQuote: true,
    finalGuard: true, firstGuard: true, firstPercent: 50, longWords: 0 };
  const paras = (n, words) => Array.from({ length: n }, (_, p) => Array.from({ length: words }, (_, w) => `p${p}w${w}`).join(" ")).join("\n\n");
  const long = paras(4, 100); // 400 words, four paragraphs.
  const replyTo = (text, whole) => replyShouldMarkRead(base, quoteShare(text, whole), 5, quotePosition(text, whole));
  // No: nothing marks, quoted or not, long or short.
  assert.equal(replyShouldMarkRead({ ...base, enabled: false }, null, 5, null), false);
  assert.equal(replyTo(`> ${"p0w0 p0w1"}\n\nyes`, long), false, "premise: an early quote in a long message marks by default in this test");
  // Fold read holds every reply back while its box is ticked, and only then.
  assert.equal(replyShouldMarkRead({ ...base, inFold: true }, null, 5, null), false);
  assert.equal(replyShouldMarkRead({ ...base, inFold: true, foldGuard: false }, null, 5, null), true);
  // A reply that quotes nothing is governed by the non-quote box alone.
  assert.equal(replyShouldMarkRead(base, null, 5, null), true);
  assert.equal(replyShouldMarkRead({ ...base, markNonQuote: false }, null, 5, null), false);
  // Size: under the share holds back only while its box is ticked (it starts unticked).
  assert.equal(replyShouldMarkRead({ ...base, quoteGuard: true }, 0.04, 5, null), false);
  assert.equal(replyShouldMarkRead(base, 0.04, 5, null), true, "size guard on by default in code: the device setting keeps it off");
  // Final paragraph: a quote ending before the last paragraph holds back; one reaching it marks.
  assert.equal(replyTo(`> p0w0 p0w1 p0w2\n\nyes`, long), false);
  assert.equal(replyTo(`> p3w0 p3w1 p3w2\n\nyes`, long), true);
  assert.equal(replyShouldMarkRead({ ...base, finalGuard: false, firstGuard: false },
    quoteShare(`> p0w0\n\nyes`, long), 5, quotePosition(`> p0w0\n\nyes`, long)), true);
  // First share of a long message: a quote ending in the first 25% holds back; past it marks.
  const early = `> ${Array.from({ length: 50 }, (_, w) => `p0w${w}`).join(" ")}\n\nyes`;
  const late = `> ${Array.from({ length: 50 }, (_, w) => `p2w${w}`).join(" ")}\n\nyes`;
  assert.equal(replyTo(early, long), false);
  // Past the first share but still before the final paragraph: the final-paragraph guard holds
  // it; with that guard off, the first-share guard alone lets it mark.
  assert.equal(replyTo(late, long), false);
  assert.equal(replyShouldMarkRead({ ...base, finalGuard: false },
    quoteShare(late, long), 5, quotePosition(late, long)), true);
  assert.equal(replyTo(`> p3w0 p3w1\n\nyes`, long), true, "a quote in the final paragraph marks");
  // Over the reader's word count a message counts as long; under it it does not, however
  // early its quote sits (at the default of over 0 words, every message counts).
  const short = paras(2, 10);
  assert.equal(replyShouldMarkRead({ ...base, finalGuard: false, longWords: 300 },
    quoteShare(`> p0w0\n\nyes`, short), 5, quotePosition(`> p0w0\n\nyes`, short)), true);
  assert.equal(replyShouldMarkRead({ ...base, finalGuard: false },
    quoteShare(`> p0w0\n\nyes`, short), 5, quotePosition(`> p0w0\n\nyes`, short)), false,
    "at over 0 words the first-share guard holds even a short message's early quote back");
  // Position itself: word counts, and a quote that is not found fails open.
  assert.deepStrictEqual(quotePosition(`> p1w0 p1w1\n\nyes`, long), { endWord: 102, totalWords: 400, beforeFinalParagraph: true });
  assert.equal(quotePosition("> words not in it\n\nyes", long), null);
  assert.equal(quotePosition("no quote", long), null);
  // Rendered blocks, not blank lines alone: a one-block message always marks on a quoted reply.
  const oneBlock = "just one paragraph with several words in it";
  assert.equal(replyTo("> just one paragraph with several words\n\nyes", oneBlock), true,
    "a one-block message did not mark: its only block is its final block");
  const bullets = "- first bullet words here\n- second bullet words here\n- third bullet words here";
  assert.equal(replyTo("> first bullet words\n\nyes", bullets), false, "a quote from an early bullet marked read");
  assert.equal(replyTo("> third bullet words\n\nyes", bullets), true, "a quote from the last bullet left it unread");
  const headed = "# A heading here\n\nSome body words follow on.\n\n```\ncode words inside\n```";
  assert.equal(replyTo("> A heading here\n\nyes", headed), false, "a quote from the heading marked read");
  assert.equal(replyTo("> code words inside\n\nyes", headed), true, "a quote from the final code block left it unread");
});

test("`#624 voice-page-modularity`: the lines between rows — a day rule, a run's days, an unmatched gap and one after the last row — from the module alone", () => {
  const { seamPlan } = ROWS;
  const clock = { now: new Date(2026, 9, 12, 15), today: 20261012, yesterday: 20261011, year: 2026 };
  const row = (day, fields = {}) => ({ role: null, shown: true, day, count: 1, ...fields });
  // Each day said once, above the first row of it.
  const days = seamPlan([row(20261010), row(20261010), row(20261012)], false, clock);
  assert.deepStrictEqual([...days.wanted.entries()].map(([at, lines]) => [at, lines.above && lines.above.kind, lines.above && lines.above.words]),
    [[0, "day", "Oct 10, Sat"], [1, null, null], [2, "day", "Today, Oct 12, Mon"]]);
  // A collapsed run's head says the days it brings; its members are said by it and want nothing.
  const run = seamPlan([row(20261010, { role: "head" }), row(20261011, { role: "member", shown: false }), row(20261012)], false, clock);
  assert.equal(run.runDays.get(0), "Oct 10 – Yesterday");
  assert.equal(run.wanted.has(1), false);
  // While a filter chooses rows, the hidden messages are a gap above the next row shown, with their days;
  // after the last row shown, a gap below it.
  const gaps = seamPlan([row(20261010), row(20261011, { shown: false, count: 3 }), row(20261012), row(20261012, { shown: false, count: 2 })], true, clock);
  assert.equal(gaps.wanted.get(2).above.kind, "gap");
  assert.match(gaps.wanted.get(2).above.words, /3\sunmatched\smessages/);
  assert.equal(gaps.wanted.get(2).below.kind, "gap");
  assert.match(gaps.wanted.get(2).below.words, /2\sunmatched\smessages/);
  // Without the filter the same hidden rows are no gap: only the days.
  assert.equal(seamPlan([row(20261010), row(20261011, { shown: false, count: 3 }), row(20261012)], false, clock).wanted.get(2).above.kind, "day");
});

test("`#2502 search-unmatched-count-spans-cards`: while a filter chooses rows, a far card, its seam or an island's gap seam ends a hidden stretch: no count runs across it", () => {
  const { seamPlan } = ROWS;
  const clock = { now: new Date(2026, 9, 12, 15), today: 20261012, yesterday: 20261011, year: 2026 };
  const row = (fields = {}) => ({ role: null, shown: true, day: 20261012, count: 1, ...fields });
  const hidden = (count) => row({ shown: false, count });
  const barrier = { role: null, shown: false, day: null, count: 0, barrier: true };
  // The grown hit (0), 10 of its island hidden after it, the island's gap seam and a far card with its seam, 10 held
  // rows hidden, then a held hit (6): 10 below the hit, 10 above the held hit. Before #2502 the held hit said 20.
  const plan = seamPlan([row(), hidden(10), barrier, barrier, barrier, hidden(10), row()], true, clock);
  assert.match(plan.wanted.get(0).below.words, /10\sunmatched\smessages/);
  assert.match(plan.wanted.get(6).above.words, /10\sunmatched\smessages/);
  assert.equal(plan.wanted.has(2) || plan.wanted.has(3) || plan.wanted.has(4), false, "a barrier wants a line");
  // A stretch with no row shown on its side (liaison 1247): its own line, right after the barrier it began after;
  // the row across the barrier says only its own stretch.
  const tail = seamPlan([row(), hidden(10), barrier, hidden(50)], true, clock);
  assert.match(tail.wanted.get(0).below.words, /10\sunmatched\smessages/);
  assert.match(tail.wanted.get(2).below.words, /50\sunmatched\smessages/);
  // Between two barriers: after the first. At the head of the list, with no barrier before: above the one that ends it.
  const between = seamPlan([barrier, hidden(21), barrier, row()], true, clock);
  assert.match(between.wanted.get(0).below.words, /21\sunmatched\smessages/);
  const head = seamPlan([hidden(7), barrier, row()], true, clock);
  assert.match(head.wanted.get(1).above.words, /7\sunmatched\smessages/);
  // Every hidden message is said exactly once: counts plus shown rows are the held rows (liaison 1247).
  const said = (plan) => [...plan.wanted.values()].flatMap((lines) => [lines.above, lines.below]).filter((one) => one && one.kind === "gap")
    .reduce((sum, one) => sum + Number(/(\d+)\sunmatched/.exec(one.words)[1]), 0);
  assert.equal(said(plan), 20);
  assert.equal(said(tail), 60);
  // Without a filter choosing rows a barrier changes nothing: the days are said as before.
  const plain = seamPlan([row({ day: 20261010 }), barrier, row({ day: 20261012 })], false, clock);
  assert.equal(plain.wanted.get(2).above.words, "Today, Oct 12, Mon");
});

test("`#624 voice-page-modularity`: Unpack's state and each thread's own choice, kept and read back, from the module alone", () => {
  const { createCardPacking, THREADS_UNPACKED_KEY, THREADS_UNPACK_SCOPE_KEY, THREADS_UNPACK_LAST_K_KEY, THREAD_CARD_STATES_KEY, THREAD_CARD_STATES_KEPT, UNPACK_LAST_K_DEFAULT } = ROWS;
  const kept = new Map();
  const storage = { getItem: (key) => (kept.has(key) ? kept.get(key) : null), setItem: (key, value) => kept.set(key, String(value)), removeItem: (key) => kept.delete(key) };
  // An older page's "on" is Unpacked; nothing kept, or nonsense, is Pack all (`#2691`).
  kept.set(THREADS_UNPACKED_KEY, "on");
  assert.equal(createCardPacking({ storage: () => storage }).mode(), "unpacked");
  kept.set(THREADS_UNPACKED_KEY, "sideways");
  const packing = createCardPacking({ storage: () => storage });
  assert.equal(packing.mode(), "packed");
  assert.equal(packing.nextMode(), "unpacked");
  // The scope and K (`#2691`): All and the default K until the reader says otherwise, kept
  // beside the state; no K, or a K under 1, changes nothing.
  assert.equal(packing.scope(), "all");
  assert.equal(packing.lastK(), UNPACK_LAST_K_DEFAULT);
  assert.equal(UNPACK_LAST_K_DEFAULT, 3);
  packing.setScope("lastk");
  packing.setLastK(7);
  assert.equal(kept.get(THREADS_UNPACK_SCOPE_KEY), "lastk");
  assert.equal(kept.get(THREADS_UNPACK_LAST_K_KEY), "7");
  packing.setLastK(0);
  assert.equal(packing.lastK(), 7, "a K under 1 was kept");
  packing.setScope("sideways");
  assert.equal(packing.scope(), "all", "a scope that is none of them was kept");
  // A kept "unread" from the three-way page is Unpacked at Last K: nothing it stood open
  // for is lost, and "unread" can come back as one more scope entry.
  kept.set(THREADS_UNPACKED_KEY, "unread");
  kept.delete(THREADS_UNPACK_SCOPE_KEY);
  const migrated = createCardPacking({ storage: () => storage });
  assert.equal(migrated.mode(), "unpacked");
  assert.equal(migrated.scope(), "lastk");
  // A thread's own choice, per channel, kept with the most recent last.
  packing.choose("C1", "T1", "unpacked");
  packing.choose("C2", "T9", "expanded");
  assert.equal(packing.choiceOf("C1", "T1"), "unpacked");
  assert.equal(packing.unpackedIn("C1"), true);
  assert.equal(packing.unpackedIn("C2"), false);
  assert.deepStrictEqual(JSON.parse(kept.get(THREAD_CARD_STATES_KEY)), [["C1\nT1", "unpacked"], ["C2\nT9", "expanded"]]);
  // Unpack pressed gives every thread of that channel back to it, and no other channel's.
  packing.setMode("unpacked", "C1");
  assert.equal(kept.get(THREADS_UNPACKED_KEY), "unpacked");
  assert.equal(packing.choiceOf("C1", "T1"), undefined);
  assert.equal(packing.choiceOf("C2", "T9"), "expanded");
  // A change from another device read again.
  kept.set(THREAD_CARD_STATES_KEY, JSON.stringify([["C3\nT3", "collapsed"], ["C3\nT4", "bogus"]]));
  kept.set(THREADS_UNPACKED_KEY, "unpacked");
  kept.set(THREADS_UNPACK_SCOPE_KEY, "lastk");
  kept.set(THREADS_UNPACK_LAST_K_KEY, "9");
  packing.reloadChoices();
  packing.reloadMode();
  assert.equal(packing.mode(), "unpacked");
  assert.equal(packing.scope(), "lastk");
  assert.equal(packing.lastK(), 9);
  assert.equal(packing.choiceOf("C3", "T3"), "collapsed");
  assert.equal(packing.choiceOf("C3", "T4"), undefined, "a state that is none of the three was kept");
  assert.equal(packing.choiceOf("C2", "T9"), undefined, "a choice not read back survived the reload");
  // Only the most recent are kept.
  for (let at = 0; at < THREAD_CARD_STATES_KEPT + 5; at += 1) packing.choose("C4", `T${at}`, "expanded");
  assert.equal(JSON.parse(kept.get(THREAD_CARD_STATES_KEY)).length, THREAD_CARD_STATES_KEPT);
});

test("`#624 voice-page-modularity`: where the bookmark's line stands among the rows, from the module alone", () => {
  const { bookmarkSpot } = ROWS;
  const row = (ids, sentMs, fields = {}) => ({ ids, sentMs, newestMs: sentMs, shown: true, ...fields });
  const rows = [row(["1"], 1000), row(["2", "3"], 2000, { newestMs: 2500 }), row(["4"], 3000, { shown: false }), row(["5"], 4000)];
  const never = () => false;
  // On the row holding its message; below a row's last message, the next row shown.
  assert.deepStrictEqual(bookmarkSpot(rows, { message_id: "2", place: "above" }, never), { index: 1, place: "above" });
  assert.deepStrictEqual(bookmarkSpot(rows, { message_id: "3", place: "below" }, never), { index: 3, place: "above" }, "a hidden row took the line");
  // A message not loaded: by its time, the first row at or past it.
  assert.deepStrictEqual(bookmarkSpot(rows, { message_id: "9", place: "above", timestamp: new Date(2400).toISOString() }, never), { index: 1, place: "above" });
  assert.deepStrictEqual(bookmarkSpot(rows, { message_id: "9", place: "below", timestamp: new Date(2500).toISOString() }, never), { index: 3, place: "above" });
  // Older than everything loaded: no line, unless the to-do window holds that time.
  assert.equal(bookmarkSpot(rows, { message_id: "9", place: "above", timestamp: new Date(10).toISOString() }, never), null);
  assert.deepStrictEqual(bookmarkSpot(rows, { message_id: "9", place: "above", timestamp: new Date(10).toISOString() }, () => true), { index: 0, place: "above" });
  // Past every row shown: below the last one shown.
  assert.deepStrictEqual(bookmarkSpot(rows, { message_id: "5", place: "below" }, never), { index: 3, place: "below" });
  assert.equal(bookmarkSpot(rows, { message_id: "9", place: "above", timestamp: "never" }, never), null);
  assert.equal(bookmarkSpot([], { message_id: "1" }, never), null);
});

test("`#624 voice-page-modularity`: the read mode, what an old record means, the cycle and the kept copy, from the module alone", () => {
  const { createReadMode, savedReadMode, nextReadMode, READ_MODES, READ_MODE_KEY } = ROWS;
  assert.deepStrictEqual([...READ_MODES], ["show", "fold", "hide"]);
  assert.deepStrictEqual(READ_MODES.map(nextReadMode), ["fold", "show", "show"], "#1168: the toggle is binary Show/Fold; any other value goes to Show");
  assert.equal(savedReadMode({ read: "collapse" }), "fold", "an older page's Collapse read is not Fold read");
  assert.equal(savedReadMode({ read: "hide" }), "fold", "a saved Hide loads as Fold on (#1168)");
  assert.equal(savedReadMode({ todo: true }), "fold", "a record saying only todo loads as Fold on (#1168)");
  assert.equal(savedReadMode({}), "show");
  const kept = new Map();
  const modes = createReadMode({ storage: () => ({ getItem: () => null, setItem: (key, value) => kept.set(key, value), removeItem() {} }) });
  assert.equal(modes.mode(), "show");
  assert.equal(modes.hiding(), false);
  modes.set("hide");
  assert.equal(modes.hiding(), true);
  assert.equal(kept.size, 0, "setting the mode kept it before the page asked");
  modes.keep();
  assert.equal(kept.get(READ_MODE_KEY), "hide");
  modes.set("fold");
  assert.equal(modes.hiding(), false);
  const refusing = createReadMode({ storage: () => ({ getItem: () => null, setItem: () => { throw new Error("full"); }, removeItem() {} }) });
  assert.doesNotThrow(() => refusing.keep(), "a device refusing storage threw out of keep()");
  assert.equal(refusing.mode(), "show", "a refused write changed the mode");
});

test("`#624 voice-page-modularity`: what the summaries say, from the module alone", () => {
  const { summaryNoteWords, summaryFailureWords, typicalSummaryMs } = ROWS;
  assert.equal(typicalSummaryMs([]), null);
  assert.equal(typicalSummaryMs([900, 100, 400]), 400, "not the median");
  assert.equal(summaryNoteWords("no key", "", []),
    "Summaries are unavailable on this server: no key. Collapsed messages keep their opening lines.");
  assert.equal(summaryNoteWords("no key!", "x", [1]),
    "Summaries are unavailable on this server: no key! Collapsed messages keep their opening lines.");
  assert.equal(summaryNoteWords("", "", []),
    "Collapsed messages show a summary instead of their opening lines. Tap More for the message itself.");
  assert.equal(summaryNoteWords("", "a model", [1500, 2500]),
    "Collapsed messages show a summary instead of their opening lines. Tap More for the message itself. " +
    "Summaries by a model. Typically 2.5s (2 measured).");
  assert.deepStrictEqual([summaryFailureWords(1, "down"), summaryFailureWords(3, "down")],
    ["one message could not be summarised: down", "3 messages could not be summarised: down"]);
});

test("`#624 voice-page-modularity`: what the author filter says, from the module alone", () => {
  const { AUTHOR_FILTERS, nextAuthorFilter, authorEmptyWords, AUTHOR_FILTER_LABELS, AUTHOR_FILTER_TITLES, AUTHOR_FILTER_CHIP_LABELS } = ROWS;
  assert.deepStrictEqual([...AUTHOR_FILTERS], ["everyone", "mine", "theirs"]);
  assert.deepStrictEqual(AUTHOR_FILTERS.map(nextAuthorFilter), ["mine", "theirs", "everyone"]);
  for (const table of [AUTHOR_FILTER_LABELS, AUTHOR_FILTER_TITLES, AUTHOR_FILTER_CHIP_LABELS]) {
    assert.deepStrictEqual(Object.keys(table), [...AUTHOR_FILTERS]);
  }
  let asked = 0;
  const hidden = () => { asked += 1; return true; };
  assert.equal(authorEmptyWords("theirs", false, false, hidden), "None of the messages loaded so far are from anyone else.");
  assert.equal(asked, 0, "asked about Hide read for Theirs");
  assert.equal(authorEmptyWords("mine", false, false, hidden),
    "Your own messages start read, so they sit in the folded runs — press h for Show read.");
  assert.equal(authorEmptyWords("mine", true, false, () => false), "None of the messages of yours loaded so far match that search.");
  assert.equal(authorEmptyWords("mine", false, true, hidden), "None of this channel's pinned messages are yours.");
  assert.equal(authorEmptyWords("theirs", true, true, hidden),
    "None of this channel's pinned messages from anyone else match that search.");
});

test("`#624 voice-page-modularity`: the kinds of link under Links and URL, kept on the device, from the module alone", () => {
  const { LINK_KINDS, LINK_KINDS_KEY, LINK_KIND_COUNT_MAX, createLinkKinds, hiddenKindWords, linkKindCountText } = ROWS;
  assert.deepStrictEqual(LINK_KINDS.map(({ kind }) => kind), ["pr", "commit", "action", "issue", "file", "other"]);
  assert.deepStrictEqual([0, 7, LINK_KIND_COUNT_MAX, LINK_KIND_COUNT_MAX + 1].map(linkKindCountText), ["", "7", "99", "99+"]);
  const counts = new Map([["pr", 2], ["commit", 0], ["action", 1], ["other", 3]]);
  assert.equal(hiddenKindWords(new Set(), counts), "");
  assert.equal(hiddenKindWords(new Set(["pr", "commit"]), counts), "PRs", "a kind that took nothing away was named");
  assert.equal(hiddenKindWords(new Set(["pr", "action"]), counts), "PRs and Actions");
  assert.equal(hiddenKindWords(new Set(["pr", "action", "other"]), counts), "PRs, Actions and Other links");
  const kept = new Map([[LINK_KINDS_KEY, JSON.stringify(["commit", "retired", 3])]]);
  const storage = { getItem: (key) => kept.get(key) ?? null, setItem: (key, value) => kept.set(key, value) };
  let raw = true;
  let refuse = false;
  const kinds = createLinkKinds({ storage: () => storage, rawStored: () => raw,
    keepRaw: (on) => { if (refuse) throw new Error("refused"); raw = on; } });
  assert.deepStrictEqual([...kinds.hidden()], ["commit"], "an unknown kind was kept");
  assert.equal(kinds.raw(), true);
  const before = kinds.hidden();
  kinds.setShown("other", false);
  kinds.setShown("pr", false);
  assert.notEqual(kinds.hidden(), before, "the set was changed in place");
  assert.equal(kept.get(LINK_KINDS_KEY), JSON.stringify(["pr", "commit", "other"]), "not kept in the buttons' order");
  kinds.setShown("commit", true);
  assert.deepStrictEqual([...kinds.hidden()].sort(), ["other", "pr"]);
  kept.set(LINK_KINDS_KEY, "not json");
  kinds.reload();
  assert.equal(kinds.hidden().size, 0, "a record that does not parse hid something");
  refuse = true;
  kinds.setRaw(false);
  assert.equal(kinds.raw(), false, "a refused write lost the choice for this page");
  raw = true;
  kinds.reloadRaw();
  assert.equal(kinds.raw(), true);
});

test("`#624 voice-page-modularity`: the order of the Threads view's cards, kept on the device, from the module alone", () => {
  const { THREAD_ORDERS, THREAD_ORDER_KEY, THREAD_ORDER_NAMES, cardTime, createThreadOrder, inThreadOrder, threadOrderAfter } = ROWS;
  assert.deepStrictEqual([...THREAD_ORDER_NAMES], ["updated", "created"]);
  assert.deepStrictEqual(THREAD_ORDER_NAMES.map(threadOrderAfter), ["created", "updated"]);
  assert.deepStrictEqual([cardTime({ at: 5, started: 2 }), cardTime({ started: 2 }), cardTime({})], [5, 2, 0]);
  assert.equal(THREAD_ORDERS.created.time({ at: 9, started: 3 }), 3);
  assert.equal(THREAD_ORDERS.created.time({ at: 9 }), 9);
  // The read keeps the newest first; the default reverses it, any other sorts stably by its time.
  const read = [{ id: "c", at: 30, started: 1 }, { id: "b", at: 20, started: 5 }, { id: "a", at: 10, started: 5 }];
  assert.deepStrictEqual(inThreadOrder(read, "updated").map((one) => one.id), ["a", "b", "c"]);
  assert.deepStrictEqual(inThreadOrder(read, "created").map((one) => one.id), ["c", "a", "b"]);
  const kept = new Map([[THREAD_ORDER_KEY, "retired"]]);
  let refuse = false;
  const storage = { getItem: (key) => kept.get(key) ?? null,
    setItem: (key, value) => { if (refuse) throw new Error("refused"); kept.set(key, value); } };
  const order = createThreadOrder({ storage: () => storage });
  assert.equal(order.current(), "updated", "an order this page does not know was kept");
  order.set("created");
  assert.deepStrictEqual([order.current(), kept.get(THREAD_ORDER_KEY), order.stored()], ["created", "created", "created"]);
  order.set("nonsense");
  assert.equal(order.current(), "updated");
  refuse = true;
  order.set("created");
  assert.equal(order.current(), "created", "a refused write lost the choice for this session");
});

test("`#624 voice-page-modularity`: a message's upstream addresses are read only in the one shape each href may take", () => {
  const { upstreamUrlOf, upstreamAppUrlOf } = ROWS;
  assert.equal(upstreamUrlOf({ upstream_url: "https://example.slack.com/archives/C1/p1" }), "https://example.slack.com/archives/C1/p1");
  assert.equal(upstreamUrlOf({ upstream_url: "http://example.com/x" }), null, "only https");
  assert.equal(upstreamUrlOf({ upstream_url: "https://exa mple.com" }), null, "no spaces");
  assert.equal(upstreamUrlOf({ upstream_url: "javascript:alert(1)" }), null);
  assert.equal(upstreamUrlOf(null), null);
  assert.equal(upstreamAppUrlOf({ upstream_app_url: "slack://channel?team=T1&id=C2&message=1.2&thread_ts=1.0" }),
    "slack://channel?team=T1&id=C2&message=1.2&thread_ts=1.0");
  assert.equal(upstreamAppUrlOf({ upstream_app_url: "slack://channel?team=T1&id=C2&evil=1" }), null);
  assert.equal(upstreamAppUrlOf({ upstream_app_url: "https://example.com" }), null);
});

test("`#624 voice-page-modularity`: how fresh the rows are said to be, and All's bounded notice, from the module alone", () => {
  const { staleWords, allNoticeWords } = ROWS;
  assert.match(staleWords("saved", Date.UTC(2026, 0, 1), false, "messages", () => "Slack"), /^Showing messages saved /);
  assert.equal(staleWords("fresh", Date.UTC(2026, 0, 1), false, "messages", () => "Slack"), "");
  assert.match(staleWords("slow", Date.UTC(2026, 0, 1), false, "messages", () => "Slack"), /slow to answer/);
  const notice = "Some threads' replies are not in All";
  assert.equal(allNoticeWords(notice, { threading: false, view: "flat", messages: [], tally: () => ({ threads: new Map() }) }), notice);
  assert.equal(allNoticeWords("other words", { threading: true, view: "flat", messages: [], tally: () => ({ threads: new Map() }) }), "other words");
});

test("`#2582 freshness-pill-blames-provider`: stale words blame the provider only on the server's evidence", () => {
  const { staleWords } = ROWS;
  const hhmm = (ms) => { const d = new Date(ms); const p = (n) => String(n).padStart(2, "0"); return `${p(d.getHours())}:${p(d.getMinutes())}`; };
  const at = 1700000000000;
  const min = 60000;
  const slack = () => "Slack";
  // No reason (including an older server that sends no stale_reason) and not_scheduled: the
  // fact only, in minutes under an hour and in hours from sixty minutes.
  assert.equal(staleWords("stale", at, false, "messages", slack, null, at + 5 * min),
    "Last read Slack 5 min ago");
  assert.equal(staleWords("stale", at, false, "messages", slack, undefined, at + 5 * min),
    "Last read Slack 5 min ago", "an older server was blamed");
  assert.equal(staleWords("stale", at, false, "messages", slack, "not_scheduled", at + 12 * min),
    "Last read Slack 12 min ago");
  assert.equal(staleWords("stale", at, false, "messages", slack, null, at + 65 * min),
    "Last read Slack 1 h ago");
  assert.equal(staleWords("stale", at, false, "messages", slack, null, at + 3 * 60 * min),
    "Last read Slack 3 h ago");
  assert.doesNotMatch(staleWords("stale", at, false, "messages", slack, null, at + 5 * min), /slow to answer|could not answer/);
  // Each server reason in its own words, reason first so a phone's ellipsis takes the time.
  assert.equal(staleWords("stale", at, false, "messages", slack, "refreshing", at + 5 * min),
    `Re-reading Slack now · since ${hhmm(at)}`);
  assert.equal(staleWords("stale", at, false, "messages", slack, "provider_rate_limited", at + 5 * min),
    `Waiting to re-read Slack · since ${hhmm(at)}`);
  assert.equal(staleWords("slow", at, false, "messages", slack, "provider_timeout", at + 5 * min),
    `Slack slow to answer · since ${hhmm(at)}`);
  assert.equal(staleWords("slow", at, false, "messages", slack, "provider_refused", at + 5 * min),
    `Slack could not answer · since ${hhmm(at)}`);
  // A read that itself timed out (the page's own evidence, no server reason) keeps the blame.
  assert.equal(staleWords("slow", at, false, "messages", slack, null, at + 5 * min),
    `Slack slow to answer · since ${hhmm(at)}`);
  // The refresh-failure words are unchanged.
  assert.equal(staleWords("failed", at, false, "messages", slack, null, at + 5 * min),
    `Refresh failed · showing messages from ${hhmm(at)}`);
});

test("`#624 voice-page-modularity`: a heading restates the body's first words or is not shown, from the module alone", () => {
  const { headingOf, headingLength } = ROWS;
  const message = { content: "Deploy at dawn\nWe ship the thing.", heading: { tag: "Ops", time: "07:00", title: "Deploy at dawn", cut: 14 } };
  const heading = headingOf(message);
  assert.equal(heading.title, "Deploy at dawn");
  assert.equal(heading.cut, 14);
  assert.equal(headingOf({ content: "short", heading: { tag: "", time: "", title: "", cut: 0 } }), null);
  assert.equal(headingOf({ content: "short" }), null);
  assert.match(headingLength(heading), /^(16|24|32|40|48|56|64|72|80|88|96|long)$/);
});
