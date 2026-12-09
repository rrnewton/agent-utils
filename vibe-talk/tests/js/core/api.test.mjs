// Tests for web/src/core/api/ on its own: the module built as the page build builds it and held
// directly, with no page around it (`#624 voice-page-modularity`). The page's behaviour over the
// same module is tested in ../voice_page.test.mjs.

import { test } from "node:test";
import assert from "node:assert/strict";

import { moduleForTests } from "../../../web/build.mjs";

/** The page's requests to its server, on ports a test supplies (web/src/core/api). */
const SERVER_API = await moduleForTests("src/core/api/index.ts");

test("`#624 voice-page-modularity`: a failed request in words, from the requests module alone", () => {
  const { readableFailure, isSlowFailure, providerWords } = SERVER_API;
  assert.equal(providerWords('Slack returned HTTP 502: {"message":"upstream timed out"}'), "upstream timed out");
  assert.equal(providerWords('X returned HTTP 502: {"message":"cut sho'), "X returned HTTP 502");
  assert.equal(providerWords('X: {"detail":"half \\"quoted\\" words","more'), 'half "quoted" words');
  assert.equal(isSlowFailure({ status: 502, detail: "deadline exceeded" }), true);
  assert.equal(isSlowFailure({ status: 400, detail: "deadline exceeded" }), false);
  assert.equal(readableFailure({ status: 504 }, "discord"), "Discord is slow to answer right now.");
  assert.equal(readableFailure({ status: 502, detail: "" }, "slack"), "Slack could not answer (HTTP 502).");
  assert.equal(readableFailure({ status: 409, message: "HTTP 409 moved: x" }, "slack"), "HTTP 409 moved: x",
    "a refusal below 500 is the server's own sentence");
  assert.equal(readableFailure(null, "slack"), "");
});

test("`#624 voice-page-modularity`: what the server says of itself is kept, a scope only as read or write, a page build only when it is news", () => {
  const facts = SERVER_API.createServerFacts();
  assert.deepStrictEqual([facts.tokenScope(), facts.threadNames(), facts.configApplied(), facts.pageBuild()], [null, false, false, ""]);
  assert.equal(facts.bootId(), null, "no boot is named before client-config");
  facts.setBootId("boot-1");
  assert.equal(facts.bootId(), "boot-1");
  facts.setBootId(undefined);
  assert.equal(facts.bootId(), null, "an older server's silence is no boot");
  facts.setBootId("");
  assert.equal(facts.bootId(), null, "an empty boot names nothing");
  facts.setTokenScope("write");
  assert.equal(facts.tokenScope(), "write");
  facts.setTokenScope("admin");
  assert.equal(facts.tokenScope(), null, "a scope this page does not know is none");
  facts.setThreadNames(true);
  facts.markConfigApplied();
  assert.deepStrictEqual([facts.threadNames(), facts.configApplied()], [true, true]);
  assert.equal(facts.notePageBuild(""), false, "no build said");
  assert.equal(facts.notePageBuild("abc"), true);
  assert.equal(facts.notePageBuild("abc"), false, "the build held is no news");
  assert.equal(facts.pageBuild(), "abc");
});

test("`#2007 vibe-talk-speech-short-links`: the internal link hosts client-config names are kept settled, and none before it says", () => {
  const facts = SERVER_API.createServerFacts();
  assert.deepStrictEqual(facts.internalLinkHosts(), [], "no host is internal before client-config");
  facts.setInternalLinkHosts(["Intranet.Example", "www.links.example.", "intranet.example", 42, ""]);
  assert.deepStrictEqual(facts.internalLinkHosts(), ["intranet.example", "links.example"]);
  facts.setInternalLinkHosts(undefined);
  assert.deepStrictEqual(facts.internalLinkHosts(), [], "an older server's silence is no hosts");
});

test("`#2730 vibe-talk-navigator-online-not-trusted`: observed connectivity starts online, follows only real outcomes, and clears at once", async () => {
  const { createApi, createConnectivity } = SERVER_API;
  const conn = createConnectivity();
  assert.equal(conn.online(), true, "a fresh page distrusted the server before any outcome");
  const seen = [];
  conn.subscribe((online) => seen.push(online));
  conn.noteOffline();
  assert.equal(conn.online(), false);
  conn.noteOnline();
  assert.equal(conn.online(), true, "one success did not clear a real failure at once");
  assert.deepEqual(seen, [false, true]);

  // Through the real api: a network failure marks offline; any HTTP answer (even 500) is reachable.
  const events = [];
  let mode = "down";
  const api = createApi({
    http: { fetch: async () => {
      if (mode === "down") throw new TypeError("Failed to fetch");
      return { ok: mode === "ok", status: mode === "ok" ? 200 : 500, text: async () => JSON.stringify({ pong: true }) };
    } },
    clock: { setTimeout: () => ({}), clearTimeout: () => {} },
    cancellation: { create: () => null },
  }, {
    token: () => "tok", readRefused: () => {}, asking: () => {}, answerer: () => "vibe-talk",
    noteReachable: () => events.push("reachable"), noteUnreachable: () => events.push("unreachable"),
  });
  await assert.rejects(api.request("/api/v1/ping"), /Could not reach/);
  mode = "http500";
  await assert.rejects(api.request("/api/v1/ping"), /HTTP 500/);
  mode = "ok";
  assert.deepEqual(await api.request("/api/v1/ping"), { pong: true });
  assert.deepEqual(events, ["unreachable", "reachable", "reachable"],
    "an HTTP error marked the page offline, or a success did not mark it online");
});
