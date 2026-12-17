// Tests for web/src/foundation/ on its own: the module built as the page build builds it and held
// directly, with no page around it (`#624 voice-page-modularity`). The page's behaviour over the
// same module is tested in ../voice_page.test.mjs.

import { test } from "node:test";
import assert from "node:assert/strict";

import { moduleForTests } from "../../../web/build.mjs";

/** The glyph widths the fold model counts lines by, and the other foundations (web/src/foundation/). */
const GLYPHS = await moduleForTests("src/foundation/index.ts");

test("`#2859 vibe-talk-composer-at-autocomplete`: the @ token at the caret, and every shape that is none", () => {
  const { mentionTriggerAt } = GLYPHS;
  const cases = [
    // [text, caret, query or null]
    ["@", 1, ""],
    ["hi @ada", 7, "ada"],
    ["hi @ada lov", 11, "ada lov"],
    ["(@ada", 5, null],
    ["!@kvm-score2", 12, null],
    ["@ada\n@bo", 8, "bo"],
    ["mail a@b", 8, null],
    ["!@ada", 5, null],
    ["@@ada", 5, null],
    ["hi.@ada", 8, null],
    ["hi @ada ", 8, null],
    ["hi @ada lov ", 12, null],
    ["`@ada`", 5, null],
    ["```\n@ada", 8, null],
    ["> @ada", 6, null],
    ["hi @1a", 6, null],
    ["@ada", 0, null],
    ["no at here", 5, null],
    [`@${"a".repeat(41)}`, 42, null],
  ];
  for (const [text, caret, query] of cases) {
    const trigger = mentionTriggerAt(text, caret);
    assert.equal(trigger?.query ?? null, query, `${JSON.stringify(text)} at ${caret}`);
    if (query !== null) assert.equal(text[trigger.at], "@", `${JSON.stringify(text)} at ${caret} named no @`);
  }
  assert.deepStrictEqual(mentionTriggerAt("hi @ada", 7), { at: 3, query: "ada" });
  assert.equal(mentionTriggerAt("hi", 9), null, "a caret past the end opened a token");
});

test("`#2859 vibe-talk-composer-at-autocomplete`: a pick converts once, in order, and only where it was picked", () => {
  const { convertMentions, deconvertMentions } = GLYPHS;
  const ada = { id: "U1", name: "Ada Lovelace" };
  const bo = { id: "U2", name: "Bo" };
  assert.deepStrictEqual(convertMentions("ask @Ada Lovelace and @Bo", [ada, bo]),
    { text: "ask <@U1> and <@U2>", converted: 2 });
  assert.deepStrictEqual(convertMentions("ask @Ada Lovelace", []),
    { text: "ask @Ada Lovelace", converted: 0 }, "an unpicked name converted");
  assert.deepStrictEqual(convertMentions("@Ada and @Ada", [{ id: "U1", name: "Ada" }]),
    { text: "<@U1> and @Ada", converted: 1 }, "one pick converted two occurrences");
  assert.deepStrictEqual(convertMentions("@Ada @Ada", [{ id: "U1", name: "Ada" }, { id: "U2", name: "Ada" }]),
    { text: "<@U1> <@U2>", converted: 2 }, "same-name picks went out of order");
  assert.deepStrictEqual(convertMentions("@Adam", [{ id: "U1", name: "Ada" }]),
    { text: "@Adam", converted: 0 }, "a longer word converted by its prefix");
  assert.deepStrictEqual(convertMentions("!@kvm-score2 -- hi", [{ id: "U9", name: "kvm" }]),
    { text: "!@kvm-score2 -- hi", converted: 0 }, "a binding word was mangled");
  assert.deepStrictEqual(convertMentions("hi @kvm-score2", [{ id: "U9", name: "kvm" }]),
    { text: "hi @kvm-score2", converted: 0 }, "a hyphen continued a person");
  assert.deepStrictEqual(convertMentions("hi @Ada, yes", [{ id: "U1", name: "Ada" }]),
    { text: "hi <@U1>, yes", converted: 1 });
  assert.deepStrictEqual(convertMentions("thanks @Ada.", [{ id: "U1", name: "Ada" }]),
    { text: "thanks <@U1>.", converted: 1 });
  assert.deepStrictEqual(convertMentions("@Ada Lovelace", [{ id: "U9", name: "Ada" }, ada]),
    { text: "<@U1>", converted: 1 }, "the longest matching name did not win");
  assert.deepStrictEqual(convertMentions("@Ada ", [{ id: "U9", name: "Ada" }, ada]),
    { text: "<@U9> ", converted: 1 }, "the short name did not win its own occurrence");
  assert.deepStrictEqual(convertMentions("> @Ada\n@Ada", [{ id: "U1", name: "Ada" }]),
    { text: "> @Ada\n<@U1>", converted: 1 }, "a quoted name converted");
  assert.deepStrictEqual(convertMentions("`@Ada` @Ada", [{ id: "U1", name: "Ada" }]),
    { text: "`@Ada` <@U1>", converted: 1 }, "a code-span name converted");
  assert.deepStrictEqual(convertMentions("```\n@Ada\n```\n@Ada", [{ id: "U1", name: "Ada" }]),
    { text: "```\n@Ada\n```\n<@U1>", converted: 1 }, "a fenced name converted");
  assert.deepStrictEqual(convertMentions("<@U9> @Ada", [{ id: "U1", name: "Ada" }]),
    { text: "<@U9> <@U1>", converted: 1 }, "a real mention was rewritten");
  assert.deepStrictEqual(convertMentions("mail a@Ada.example", [{ id: "U1", name: "Ada" }]),
    { text: "mail a@Ada.example", converted: 0 }, "an address converted");
  assert.equal(deconvertMentions("<@U1> and <@U9>", [ada]), "@Ada Lovelace and <@U9>");
  assert.equal(deconvertMentions("no tokens", [ada]), "no tokens");
});

test("`#2859 vibe-talk-composer-at-autocomplete`: candidates rank thread, recency and match, capped at eight", () => {
  const { mentionCandidatesFrom, rankMentionCandidates } = GLYPHS;
  const people = mentionCandidatesFrom([
    { authorId: "U1", author: "Ada Lovelace", authorIsBot: false, timeMs: 100, inThread: false },
    { authorId: "U2", author: "Bo", authorIsBot: true, timeMs: 300, inThread: true },
    { authorId: "U1", author: "Ada Lovelace", authorIsBot: false, timeMs: 200, inThread: true },
    { authorId: "ME", author: "The Owner", authorIsBot: false, timeMs: 400, inThread: true },
  ], [
    { id: "U3", name: "Renée", bot: false },
    { id: "ME", name: "The Owner", bot: false },
  ], new Set(["ME"]));
  assert.deepStrictEqual(people.map((one) => one.id).sort(), ["U1", "U2", "U3"], "the owner was offered or a person went missing");
  const ada = people.find((one) => one.id === "U1");
  assert.deepStrictEqual([ada.spokeCount, ada.lastSpokeMs, ada.inThread], [2, 200, true]);
  assert.deepStrictEqual(rankMentionCandidates(people, "").map((one) => one.id), ["U2", "U1", "U3"],
    "thread speakers and recency did not rank first");
  assert.deepStrictEqual(rankMentionCandidates(people, "lov").map((one) => one.id), ["U1"]);
  assert.deepStrictEqual(rankMentionCandidates(people, "ren").map((one) => one.id), ["U3"], "a folded name did not match");
  assert.deepStrictEqual(rankMentionCandidates(people, "zz"), []);
  const many = Array.from({ length: 10 }, (_one, n) => ({
    id: `U${n}`, name: `Person ${n}`, bot: false, inThread: false, lastSpokeMs: n, spokeCount: 1,
  }));
  assert.equal(rankMentionCandidates(many, "").length, 8, "the popup offered more than eight rows");
  assert.deepStrictEqual(rankMentionCandidates(many, "").map((one) => one.id),
    ["U9", "U8", "U7", "U6", "U5", "U4", "U3", "U2"]);
});

test("`#2859 vibe-talk-composer-at-autocomplete`: kept picks are bounded and only picks survive a read back", () => {
  const { mentionPicksOf, MENTION_PICKS_MAX } = GLYPHS;
  assert.deepStrictEqual(mentionPicksOf([
    { id: "U1", name: "Ada" },
    { id: "", name: "No Id" },
    { id: "U2", name: "Two\nLines" },
    { id: "U3" },
    "junk",
    null,
  ]), [{ id: "U1", name: "Ada" }]);
  assert.deepStrictEqual(mentionPicksOf("junk"), []);
  const many = Array.from({ length: MENTION_PICKS_MAX + 6 }, (_one, n) => ({ id: `U${n}`, name: `Person ${n}` }));
  assert.equal(mentionPicksOf(many).length, MENTION_PICKS_MAX);
});

test("`#624 voice-page-modularity`: the reader's writes run one after another, a failure stopping none after it, from the module alone", async () => {
  const { createSerialQueue } = GLYPHS;
  const queue = createSerialQueue();
  const order = [];
  let release;
  const first = queue.run(() => new Promise((resolve) => { release = resolve; }).then(() => { order.push("first"); return 1; }));
  const second = queue.run(async () => { order.push("second"); throw new Error("refused"); });
  const third = queue.run(async () => { order.push("third"); return 3; });
  await Promise.resolve();
  assert.deepStrictEqual(order, [], "a task started before the one ahead of it settled");
  release();
  assert.equal(await first, 1);
  await assert.rejects(second, /refused/);
  assert.equal(await third, 3, "a failure stopped the task after it");
  assert.deepStrictEqual(order, ["first", "second", "third"]);
});

test("`#624 voice-page-modularity`: the links a message's text holds as written, from the module alone", () => {
  const { linksIn, trimAddress } = GLYPHS;
  assert.deepStrictEqual(linksIn("see [the log](https://ci.example/run/1) and <https://a.example|A> or https://b.example/x."),
    [{ href: "https://ci.example/run/1", name: "the log" }, { href: "https://a.example", name: "A" }, { href: "https://b.example/x", name: "https://b.example/x" }]);
  assert.deepStrictEqual(linksIn("xhttps://not.a.link [no](ftp://x) [](https://e.example)"),
    [{ href: "https://e.example", name: "https://e.example" }]);
  assert.equal(trimAddress("https://en.wikipedia.org/wiki/Mercury_(planet))."), "https://en.wikipedia.org/wiki/Mercury_(planet)");
  assert.deepStrictEqual(linksIn(null), []);
});

test("`#1898 vibe-talk-nested-slack-link-in-markdown-label`: a link nested in a Markdown label names the outer link by its words", () => {
  const { linksIn, unwrappedLabel } = GLYPHS;
  // The owner's shape: a Slack `<url|label>` inside a Markdown `[label](url)`; the outer
  // address is the link's, and its name is the nested label's words, never the raw markup.
  assert.deepStrictEqual(
    linksIn("[<http://interncache-all.example.test/manifold/|interncache-all.example.test/manifold/>…/ipfsmf-test-site-loader.html#…](<https://interncache-all.example.test/manifold/flat/ipfsmf-test-site-loader.html#bafy>)"),
    [{ href: "https://interncache-all.example.test/manifold/flat/ipfsmf-test-site-loader.html#bafy", name: "interncache-all.example.test/manifold/…/ipfsmf-test-site-loader.html#…" }]);
  // A nested `<url>` names the outer link by the address it carries.
  assert.deepStrictEqual(linksIn("look [<https://a.example/x>](https://b.example/y) end"),
    [{ href: "https://b.example/y", name: "https://a.example/x" }]);
  assert.deepStrictEqual(linksIn("[see <https://c.example|the doc>](https://d.example)"),
    [{ href: "https://d.example", name: "see the doc" }]);
  // Plain Markdown links and plain Slack links keep the names they always had.
  assert.deepStrictEqual(linksIn("Read [the quarterly plan](https://example.test/x) and <https://a.example|A>"),
    [{ href: "https://example.test/x", name: "the quarterly plan" }, { href: "https://a.example", name: "A" }]);
  assert.equal(unwrappedLabel("see <https://c.example|the doc> and <https://a.example/x>"), "see the doc and https://a.example/x");
  assert.equal(unwrappedLabel("no links <@U1> [brackets]"), "no links <@U1> [brackets]");
});

test("`reader-highlight-sync`: a timestamp citation weighs nothing in a sentence's share", () => {
  const { spokenSentenceLength } = GLYPHS;
  assert.equal(spokenSentenceLength("Ada shipped the fix."), 20);
  assert.equal(spokenSentenceLength("Ada shipped the fix (09:51 ↩)."), 20);
  assert.equal(spokenSentenceLength("(09:51 ↩)."), 0, "a citation alone was said as text");
  assert.equal(spokenSentenceLength("at 13:33 we ship (as planned)."), 30, "prose was dropped");
});
