// Tests for web/src/foundation/gotoref.ts on its own: what a pasted or typed
// "go to message" text is read as (`#2927 goto-message`). The modal that acts on the
// reading is tested in ../page/goto-message.mjs; the server resolution the
// reading asks for is tested in ../../goto_refs.rs.

import { test } from "node:test";
import assert from "node:assert/strict";

import { moduleForTests } from "../../../web/build.mjs";

const GOTO = await moduleForTests("src/foundation/gotoref.ts");
const { readGotoText } = GOTO;

test("`#2927 goto-message`: a bare number is a message number, commas and all", () => {
  assert.deepStrictEqual(readGotoText("1863"), { kind: "message", n: 1863 });
  assert.deepStrictEqual(readGotoText("  1863  "), { kind: "message", n: 1863 });
  assert.deepStrictEqual(readGotoText("1,863"), { kind: "message", n: 1863 });
  assert.deepStrictEqual(readGotoText("12"), { kind: "message", n: 12 });
});

test("`#2927 goto-message`: the mangled shapes agents produce still name the message", () => {
  // The owner's example: '(:1863):'.
  assert.deepStrictEqual(readGotoText("(:1863):"), { kind: "message", n: 1863 });
  assert.deepStrictEqual(readGotoText(":1863"), { kind: "message", n: 1863 });
  assert.deepStrictEqual(readGotoText(":1863:"), { kind: "message", n: 1863 });
  assert.deepStrictEqual(readGotoText("#1863"), { kind: "message", n: 1863 });
  assert.deepStrictEqual(readGotoText("(1863)"), { kind: "message", n: 1863 });
  assert.deepStrictEqual(readGotoText("[1863]"), { kind: "message", n: 1863 });
  assert.deepStrictEqual(readGotoText("1863."), { kind: "message", n: 1863 });
  assert.deepStrictEqual(readGotoText("`1863`"), { kind: "message", n: 1863 });
});

test("`#2927 goto-message`: well-formed short references name their kinds", () => {
  assert.deepStrictEqual(readGotoText(":email:1863"), { kind: "message", n: 1863 });
  assert.deepStrictEqual(readGotoText(":msg:12"), { kind: "message", n: 12 });
  assert.deepStrictEqual(readGotoText(":thread:60"), { kind: "thread", n: 60 });
  assert.deepStrictEqual(readGotoText(":issue:1565"), { kind: "issue", n: 1565 });
  assert.deepStrictEqual(readGotoText("thread 60"), { kind: "thread", n: 60 });
  assert.deepStrictEqual(readGotoText("message 1863"), { kind: "message", n: 1863 });
});

test("`#2927 goto-message`: the drawn glyph forms name their thread and message", () => {
  assert.deepStrictEqual(readGotoText("🧵60"), { kind: "thread", n: 60 });
  assert.deepStrictEqual(readGotoText("🧵060/runner-wedged"), { kind: "thread", n: 60 });
  assert.deepStrictEqual(readGotoText("✉️1863"), { kind: "message", n: 1863 });
  assert.deepStrictEqual(readGotoText("✉1863"), { kind: "message", n: 1863 });
  assert.deepStrictEqual(readGotoText("🧵runner-wedged"), { kind: "thread-slug", slug: "runner-wedged" });
  assert.deepStrictEqual(readGotoText("runner-wedged"), { kind: "thread-slug", slug: "runner-wedged" });
});

test("`#2927 goto-message`: a vibe-talk deep link is read here, a chat link goes to the server", () => {
  assert.deepStrictEqual(
    readGotoText("https://talk.example.invalid/?c=C123&v=all&m=slack%3AC123%3A1700000000.000100"),
    { kind: "ref", shortKind: null, ref: { service: "slack", channel: "C123", message: "1700000000.000100", thread: null } });
  assert.deepStrictEqual(
    readGotoText("?c=C123&v=thread&t=1700000000.000100"),
    { kind: "ref", shortKind: "thread", ref: { service: "", channel: "C123", message: null, thread: "1700000000.000100" } });
  assert.deepStrictEqual(
    readGotoText("https://ws.slack.com/archives/C123/p1700000000000100"),
    { kind: "link", url: "https://ws.slack.com/archives/C123/p1700000000000100" });
  assert.deepStrictEqual(
    readGotoText("[the message](https://discord.com/channels/9/111/204)"),
    { kind: "link", url: "https://discord.com/channels/9/111/204" });
});

test("`#2927 goto-message`: what names nothing is read as nothing", () => {
  assert.deepStrictEqual(readGotoText(""), { kind: "none" });
  assert.deepStrictEqual(readGotoText("   "), { kind: "none" });
  assert.deepStrictEqual(readGotoText("hello there"), { kind: "none" });
  assert.deepStrictEqual(readGotoText("see 1863 and 60"), { kind: "none" });
  assert.deepStrictEqual(readGotoText(":email:"), { kind: "none" });
  assert.deepStrictEqual(readGotoText(null), { kind: "none" });
  assert.deepStrictEqual(readGotoText(undefined), { kind: "none" });
});
