// Tests for web/src/core/api/ on its own: the module built as the page build builds it and held
// directly, with no page around it (`#624 voice-page-modularity`). The page's behaviour over the
// same module is tested in ../voice_page.test.mjs.

import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync, readdirSync } from "node:fs";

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
    token: () => "tok", credentialInvalid: () => {}, asking: () => {},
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

test("`#3469 system-messages-page`: the flagged routes are matched whole, and an explicit ask is never one", () => {
  const { isSystemReadPath } = SERVER_API;
  // Every read the page displays, in the shapes it really builds them: an encoded channel,
  // a query, and the bare list routes, which are the ones a query turns up on first.
  const flagged = [
    "/api/v1/search?q=kestrel",
    "/api/v1/channels/c%20one/timeline?view=flat&limit=50",
    "/api/v1/channels/c/page?limit=50",
    "/api/v1/channels/c/search?q=kestrel&below=1",
    "/api/v1/channels/c/layout?view=main",
    "/api/v1/channels/c/threads/t%2Fone/layout",
    "/api/v1/channels/c/pins",
    "/api/v1/channels/c/pinned-threads?limit=50",
    "/api/v1/channels/c/message-labels",
    "/api/v1/transcripts/c/2026-12-21?limit=50",
  ];
  assert.deepStrictEqual(flagged.filter((path) => !isSystemReadPath(path)), [],
    "a read the page displays wouldn't carry the flag");
  // The rest, and the reasons differ. An explicit ask names a message the reader chose, so
  // speaking it, preparing it, summarising it or resolving its short reference has no flag
  // to read. Catchup, Documents, the labels tally, the transcripts index and the thread-pin
  // records exclude infrastructure always. The all-channel stream draws nothing. Lists are
  // named without their members, so a write's neighbour can't slip in, and whole-route
  // matching is what keeps a lookalike out.
  const never = [
    "/api/v1/channels/c/messages/m",
    "/api/v1/channels/c/messages/m/summary",
    "/api/v1/channels/c/messages/m/summary?with=n",
    "/api/v1/speech/prepare",
    "/api/v1/speech/ticket-for-m?selection=tap",
    "/api/v1/channels/c/short-refs/resolve?q=12",
    "/api/v1/channels/c/catchup/preview",
    "/api/v1/documents/search?q=kestrel",
    "/api/v1/documents?limit=100",
    "/api/v1/labels",
    "/api/v1/channels/c/labels",
    "/api/v1/transcripts",
    "/api/v1/channels/c/thread-pins",
    "/api/v1/channels/c/thread-pins/t",
    "/api/v1/channels/c/pins/m",
    "/api/v1/channels/c/message-labels/m",
    "/api/v1/channels/c/stream",
    "/api/v1/live/stream",
    "/api/v1/channels/c/messages",
    "/api/v1/channels/c/recap",
    "/api/v1/channels/c/todo?limit=50",
    "/api/v1/channels/c/timelinex?view=flat",
    "/api/v1/searchx?q=kestrel",
    "/api/v1/channels/c/pinsx",
    "/api/v1/transcripts/c/2026-12-21/extra",
    "/api/v1/channels/c/threads/t/layoutx",
    "/api/v1/client-settings",
  ];
  assert.deepStrictEqual(never.filter((path) => isSystemReadPath(path)), [],
    "a route that must stay clear of the toggle would carry its flag");
});

/**
 * A client on a scripted server, for the epoch tests: each step answers, and may move the
 * toggle while the request is on the wire, which is the whole of what the epoch is for.
 */
function systemClient(script, state) {
  const { createApi } = SERVER_API;
  const seen = [];
  let refusals = 0;
  const api = createApi({
    http: { fetch: async (path, init) => {
      seen.push({ path, method: init.method });
      const step = script.shift();
      assert.ok(step, `the client sent a request the script didn't expect: ${path}`);
      if (step.flip) Object.assign(state, step.flip);
      if (step.abort) step.abort.aborted = true;
      if (step.throws) throw new TypeError("Failed to fetch");
      return step.response;
    } },
    clock: { setTimeout: () => ({}), clearTimeout: () => {} },
    cancellation: { create: () => null },
  }, { token: () => "tok", credentialInvalid: () => { refusals += 1; },
    ...(state === null ? {} : { systemReads: () => ({ ...state }) }) });
  return { api, seen, refusals: () => refusals };
}
const ok = (body) => ({ ok: true, status: 200, text: async () => JSON.stringify(body) });
const refused = () => ({ ok: false, status: 502,
  text: async () => JSON.stringify({ error: "chat_error", detail: "the provider is down" }) });

test("`#3469 system-messages-page`: the client flags a read only while traffic is shown, and the toggle is the one thing that decides it", async () => {
  const state = { shown: true, epoch: 0 };
  const { api, seen } = systemClient([
    { response: ok({ n: 1 }) }, { response: ok({ n: 2 }) }, { response: ok({ n: 3 }) },
    { response: ok({ n: 4 }) }, { response: ok({ n: 5 }) }, { response: ok({ n: 6 }) },
  ], state);
  await api.request("/api/v1/channels/c/timeline?view=flat&limit=50");
  // A caller's own copy goes either way, in whatever spelling: the server settles on
  // `include_system=true`, never `=1`, and two copies would let a stale caller win.
  await api.request("/api/v1/channels/c/page?limit=1&include_system=1");
  // Documents' search for a discussion root displays nothing it reads, so it opts out.
  await api.request("/api/v1/channels/c/page?limit=100", { applySystemToggle: false });
  // A write to a flagged list isn't a read of it.
  await api.request("/api/v1/channels/c/pins", { method: "PUT", body: {} });
  // An explicit ask, while traffic is shown: the reader named that message.
  await api.request("/api/v1/channels/c/messages/m/summary");
  state.shown = false;
  await api.request("/api/v1/channels/c/timeline?view=flat&include_system=true&limit=50");
  assert.deepStrictEqual(seen.map((one) => one.path), [
    "/api/v1/channels/c/timeline?view=flat&limit=50&include_system=true",
    "/api/v1/channels/c/page?limit=1&include_system=true",
    "/api/v1/channels/c/page?limit=100",
    "/api/v1/channels/c/pins",
    "/api/v1/channels/c/messages/m/summary",
    "/api/v1/channels/c/timeline?view=flat&limit=50",
  ], "the flag wasn't the toggle's alone to decide");

  // No toggle wired at all — a double, a tool — means no flag and no discard.
  const bare = systemClient([{ response: ok({ n: 1 }) }], null);
  assert.deepStrictEqual(await bare.api.request("/api/v1/channels/c/pins"), { n: 1 });
  assert.deepStrictEqual(bare.seen.map((one) => one.path), ["/api/v1/channels/c/pins"]);
});

test("`#3469 system-messages-page`: an answer from the other state is discarded, success and failure alike, for as long as the toggle keeps moving", async () => {
  // A success overtaken: its rows would rebuild a cover the toggle just dropped.
  const state = { shown: true, epoch: 0 };
  const success = systemClient([
    { response: ok({ n: "stale" }), flip: { shown: false, epoch: 1 } },
    { response: ok({ n: "fresh" }) },
  ], state);
  assert.deepStrictEqual(await success.api.request("/api/v1/channels/c/timeline?view=flat"),
    { n: "fresh" }, "the caller got the other state's rows");
  assert.deepStrictEqual(success.seen.map((one) => one.path), [
    "/api/v1/channels/c/timeline?view=flat&include_system=true",
    "/api/v1/channels/c/timeline?view=flat",
  ], "the same request didn't go again under the epoch now standing");

  // A failure overtaken says nothing about this state either, so it goes again rather
  // than surfacing as this read's error.
  const failure = systemClient([
    { response: refused(), flip: { shown: true, epoch: 2 } },
    { response: ok({ n: "fresh" }) },
  ], state);
  assert.deepStrictEqual(await failure.api.request("/api/v1/channels/c/pins"), { n: "fresh" },
    "a refusal from the other state was handed to the caller");
  // And a network failure is a failure like any other.
  const down = systemClient([
    { throws: true, flip: { shown: false, epoch: 3 } },
    { response: ok({ n: "fresh" }) },
  ], state);
  assert.deepStrictEqual(await down.api.request("/api/v1/channels/c/pins"), { n: "fresh" });

  // The reader moving it twice while one read travels: only the last state counts.
  const twice = systemClient([
    { response: ok({ n: 1 }), flip: { shown: true, epoch: 4 } },
    { response: ok({ n: 2 }), flip: { shown: false, epoch: 5 } },
    { response: ok({ n: 3 }) },
  ], state);
  assert.deepStrictEqual(await twice.api.request("/api/v1/channels/c/pins"), { n: 3 });
  assert.equal(twice.seen.length, 3);

  // A failure in the state still standing is the caller's, unchanged.
  const standing = systemClient([{ response: refused() }], state);
  await assert.rejects(standing.api.request("/api/v1/channels/c/pins"), /502/);
  assert.equal(standing.seen.length, 1, "an answer nobody overtook was asked for again");
});

test("`#3469 system-messages-page`: a caller that aborted keeps what stopping gave it", async () => {
  // One exception to the discard. A preempted read asked to stop, and re-issuing it
  // would resurrect work the page has already replaced.
  const state = { shown: true, epoch: 0 };
  const signal = { aborted: false };
  const answered = systemClient([
    { response: ok({ n: "stopped" }), flip: { shown: false, epoch: 1 }, abort: signal },
  ], state);
  assert.deepStrictEqual(await answered.api.request("/api/v1/channels/c/timeline?view=flat",
    { signal }), { n: "stopped" });
  assert.equal(answered.seen.length, 1, "an aborted read was sent again");

  const stopped = { aborted: false };
  const failed = systemClient([
    { throws: true, flip: { shown: true, epoch: 2 }, abort: stopped },
  ], state);
  await assert.rejects(
    failed.api.request("/api/v1/channels/c/timeline?view=flat", { signal: stopped }),
    (error) => error.name === "AbortError",
    "an aborted read didn't leave quietly as an abort");
  assert.equal(failed.seen.length, 1);
});

test("`#3469` review: a stale refusal isn't asked again, whatever the connection does next", async () => {
  // A refusal the server's code names describes the credential, not the toggle
  // state. Asking again let a dropped connection answer in its place, and the
  // rows a revoked token read then stood on screen labelled offline. Ordinary
  // failures still go again; that's the test above. Only the invalid token ends
  // what it read, though: a scoped 403 keeps every row.
  for (const [status, code, forgets] of [[401, "unauthenticated", 1], [403, "forbidden", 0]]) {
    const state = { shown: true, epoch: 0 };
    const client = systemClient([
      { response: { ok: false, status,
          text: async () => JSON.stringify({ error: code, detail: "refused" }) },
        flip: { shown: false, epoch: 1 } },
      { throws: true },
    ], state);
    const error = await client.api.request("/api/v1/channels/c/timeline?view=flat")
      .then(() => null, (failure) => failure);
    assert.equal(error?.refused, true, `a stale ${status} came back as something else`);
    assert.equal(error.refusal, status === 401 ? "invalid" : "scoped");
    assert.equal(error.status, status);
    assert.notEqual(error.network, true, "the dropped connection answered for the refusal");
    assert.equal(client.seen.length, 1, `a stale ${status} was asked again`);
    assert.equal(client.refusals(), forgets, `${code} forgot ${client.refusals()} times`);
  }
});

test("`#3469` review: the code separates a gone token from a scoped refusal", () => {
  const { classifyRefusal } = SERVER_API;
  assert.equal(classifyRefusal(401, "unauthenticated"), "invalid");
  // Every scoped code the server answers today. A read token opening Discuss and
  // the test credential meeting its allowlist are the first three, and they're
  // why status alone couldn't decide this.
  for (const code of ["forbidden", "test_read_route_refused", "test_read_speech_refused",
      "test_read_cache_only", "channel_not_writable", "channel_directory_denied",
      "probe_disabled", "send_not_requested"]) {
    assert.equal(classifyRefusal(403, code), "scoped", code);
  }
  // Nothing without this server's own code, and no code under the other status.
  for (const [status, code] of [[401, null], [401, "unauthorized"], [401, "forbidden"],
      [403, null], [403, "unauthenticated"], [403, "request_refused"], [500, "unauthenticated"]]) {
    assert.equal(classifyRefusal(status, code), null, `${status} ${code}`);
  }
});

test("`#3469` fold: every refusal code the page's HTTP server answers is one the page classifies", () => {
  const { classifyRefusal, refusalCodeOf } = SERVER_API;
  // The hand-copied list above can't notice a code added on the server, and a
  // scoped code the page doesn't know reads as no refusal at all: a stream
  // retries it forever and settings sync keeps asking. So discover them from
  // the page's HTTP server itself — every module under src/http, not the one
  // file the first scan read (`#3469` surfaces review), since the bearer
  // layer and the voice socket answer refusals of their own and a 403 in a
  // module added beside them wouldn't have been seen at all. They reuse
  // `AuthError` today, whose codes the api sites name. MCP isn't here: the
  // page never speaks it, and its bland 401 carries no code of this
  // contract's. A site either spells its code beside the status, or maps
  // `OpError` variants to one, whose codes live with the error; anything
  // else fails loud rather than going undiscovered, a numeric status
  // included. A `_tests.rs` module isn't a site at all: mod.rs declares it
  // `#[cfg(test)]`, so the status it names is one it asserts the server
  // answered, not one it answers — `#3510`'s render-stamp tests assert the
  // bearer layer's 401 that way, and that refusal's code stands at its own
  // site in api.rs.
  const http = new URL("../../../src/http/", import.meta.url);
  const modules = readdirSync(http, { recursive: true })
    .filter((name) => String(name).endsWith(".rs") && !String(name).endsWith("_tests.rs"))
    .map((name) => [`src/http/${name}`,
      readFileSync(new URL(String(name), http), "utf8")]);
  assert.ok(modules.some(([name]) => name === "src/http/api.rs")
    && modules.some(([name]) => name === "src/http/bearer_layer.rs"),
    `the scan isn't looking at the page's HTTP server: ${modules.map(([name]) => name)}`);
  const ops = readFileSync(new URL("../../../src/ops.rs", import.meta.url), "utf8");
  const sites = modules.flatMap(([name, source]) =>
    [...source.matchAll(/StatusCode::(UNAUTHORIZED|FORBIDDEN)/g)]
      .map((site) => ({ name, source, site })));
  assert.ok(sites.length > 0,
    "the scan found no 401 or 403 under src/http; it is looking in the wrong place");
  for (const [name, source] of modules) {
    assert.doesNotMatch(source, /StatusCode::(?:from_u16|from)\s*\(\s*(?:401|403)\b/,
      `a numeric refusal status in ${name} is a shape this scan can't read`);
  }
  const discovered = [];
  for (const { name, source, site } of sites) {
    const status = site[1] === "UNAUTHORIZED" ? 401 : 403;
    const after = source.slice(site.index + site[0].length);
    const literal = /^\s*,\s*"([a-z_]+)"/.exec(after);
    const line = source.slice(source.lastIndexOf("\n", site.index) + 1,
      source.indexOf("\n", site.index));
    const codes = literal ? [literal[1]] : [...line.matchAll(/OpError::(\w+)/g)].map((variant) => {
      const code = new RegExp(`Self::${variant[1]} => "([a-z_]+)"`).exec(ops);
      assert.ok(code, `OpError::${variant[1]} answers ${status} and ops.rs names no code for it`);
      return code[1];
    });
    assert.ok(codes.length > 0,
      `a ${status} in ${name} names its code in a shape this scan can't read: ${line.trim()}`);
    for (const code of codes) discovered.push([status, code]);
  }
  assert.ok(discovered.length >= sites.length, "the scan discovered fewer codes than sites");
  for (const [status, code] of discovered) {
    assert.equal(classifyRefusal(status, code), status === 401 ? "invalid" : "scoped",
      `${status} ${code} is a code this server answers and the page doesn't classify`);
  }
  // The whole contract body, as the REST client requires it. A gateway
  // spelling only the code names nothing; one spelling the whole body is the
  // residual `refusalCodeOf` names, and this is where it shows.
  assert.equal(refusalCodeOf(JSON.stringify({ error: "unauthenticated" })), null,
    "a gateway's JSON spelling only the code wiped the page through a stream");
  assert.equal(refusalCodeOf(JSON.stringify({ error: "unauthenticated", detail: "gone" })),
    "unauthenticated");
  assert.equal(refusalCodeOf("not json"), null);
});

/** A client whose answers land when the test says, over a credential the test holds. */
function credentialClient(state = null) {
  const { createApi, createCredentialSession } = SERVER_API;
  const wire = [];
  const events = [];
  let held = "old-token";
  let forgets = 0;
  const credential = createCredentialSession(() => held, () => { forgets += 1; });
  const api = createApi({
    http: { fetch: (path, init) => {
      let resolve, reject;
      const promise = new Promise((res, rej) => { resolve = res; reject = rej; });
      wire.push({ path, init, resolve, reject });
      return promise;
    } },
    clock: { setTimeout: () => ({}), clearTimeout: () => {} },
    cancellation: { create: () => null },
  }, { token: () => held, credential, credentialInvalid: () => { forgets += 1; },
    asking: () => {},
    noteReachable: () => events.push("reachable"), noteUnreachable: () => events.push("unreachable"),
    ...(state === null ? {} : { systemReads: () => ({ ...state }) }) });
  return { api, wire, events, credential, forgets: () => forgets,
    replace: (token) => { held = token; } };
}
const answer = (status, body) => ({ ok: status < 300, status,
  text: async () => JSON.stringify(body) });
const invalid = () => answer(401, { error: "unauthenticated", detail: "gone" });

test("`#3469` review: a late answer of a gone credential reaches nobody, and an old refusal can't wipe the new one", async () => {
  // Rows on the wire beside the request that met the revocation: the forget ran
  // first, so their success is stale rather than a reason to rebuild the cache.
  // A write answers to the same generation, since a request is a request.
  const client = credentialClient();
  const rows = client.api.request("/api/v1/channels/c/timeline");
  const write = client.api.request("/api/v1/settings", { method: "PUT", body: {} });
  const refused = client.api.request("/api/v1/client-config");
  // Sent before the refusal, deliberately (`#3469` fold). This used to go out
  // afterwards, which is exactly what a standing-down client won't do now;
  // what's under test here is an old request still travelling when the reader
  // saves its replacement.
  const late = client.api.request("/api/v1/channels/c/timeline");
  assert.deepEqual(client.wire.map((one) => one.init.headers.Authorization),
    ["Bearer old-token", "Bearer old-token", "Bearer old-token", "Bearer old-token"]);
  client.wire[2].resolve(invalid());
  await assert.rejects(refused, (error) => error.refusal === "invalid");
  assert.equal(client.forgets(), 1);
  assert.equal(client.credential.refused(), true);
  client.wire[0].resolve(answer(200, { messages: ["old row"] }));
  client.wire[1].reject(new TypeError("Failed to fetch"));
  await assert.rejects(rows, (error) => error.credentialStale === true);
  await assert.rejects(write, (error) => error.credentialStale === true);
  assert.deepEqual(client.events, ["reachable"],
    "a gone credential's answer judged the connection");

  // The reader saves a replacement while an old request still travels. Its 401
  // describes the token nobody holds, so it clears nothing the new one read.
  client.credential.invalidate();
  client.replace("new-token");
  client.credential.adopt("new-token");
  const fresh = client.api.request("/api/v1/channels/c/timeline");
  assert.equal(client.wire[4].init.headers.Authorization, "Bearer new-token");
  client.wire[4].resolve(answer(200, { messages: ["new row"] }));
  assert.deepEqual(await fresh, { messages: ["new row"] });
  client.wire[3].resolve(invalid());
  await assert.rejects(late, (error) => error.credentialStale === true);
  assert.equal(client.forgets(), 1, "the old token's refusal wiped the new token's page");
  assert.equal(client.credential.refused(), false);
});

test("`#3469` review: a scoped refusal keeps the generation, and a gateway's 401 names no credential", async () => {
  const client = credentialClient();
  const discuss = client.api.request("/api/v1/channels/c/catchup/preview");
  const rows = client.api.request("/api/v1/channels/c/timeline");
  client.wire[0].resolve(answer(403, { error: "forbidden", detail: "this token may read but not post" }));
  await assert.rejects(discuss, (error) => error.refusal === "scoped" && error.refused === true);
  client.wire[1].resolve(answer(200, { messages: ["kept"] }));
  assert.deepEqual(await rows, { messages: ["kept"] },
    "a scoped 403 ended the generation around a read it may make");
  // The test credential's own cases, and a proxy's JSON with no code of ours.
  for (const body of [{ error: "test_read_route_refused", detail: "no" },
      { error: "test_read_cache_only", detail: "cache" }]) {
    const ask = client.api.request("/api/v1/channels/c/timeline");
    client.wire.at(-1).resolve(answer(403, body));
    await assert.rejects(ask, (error) => error.refusal === "scoped");
  }
  const gateway = client.api.request("/api/v1/channels/c/timeline");
  client.wire.at(-1).resolve(answer(401, { message: "proxy authentication" }));
  // Not refused, coded only (`#3469` fold): status alone bounced the reader
  // to the sign-in form for a proxy and stopped the poll behind it.
  await assert.rejects(gateway, (error) => error.refused === false && error.refusal === undefined);
  assert.equal(client.forgets(), 0);
});

test("`#3469` fold: the session remembers what it last saw, and a local change is adopted rather than noticed", () => {
  const { createCredentialSession } = SERVER_API;
  let held = "old-token";
  const forgets = [];
  const session = createCredentialSession(() => held, (why) => forgets.push(why));
  assert.equal(session.capture().token, "old-token");
  // Another tab, with nothing in flight. The noticing capture stands down and
  // the forget runs once; the next capture is the replacement's own.
  held = "new-token";
  assert.equal(session.capture(), null, "the noticing request went out");
  assert.deepEqual(forgets, ["replaced"]);
  assert.equal(session.capture().token, "new-token");
  // The storage listener's way in, and only once per change.
  held = "third-token";
  assert.equal(session.recheck(), true);
  assert.equal(session.recheck(), false, "one replacement was forgotten twice");
  assert.deepEqual(forgets, ["replaced", "replaced"]);
  // The screen-identity check reaches the forget with the replacement already
  // held, so `invalidate` adopts it and no second clear follows.
  held = "fourth-token";
  session.invalidate();
  assert.equal(session.capture().token, "fourth-token");
  assert.equal(forgets.length, 2, "an invalidated replacement was noticed again");
  // A refusal stands through its own forget, and a Save of the same token is
  // what lifts it.
  const capture = session.capture();
  assert.equal(session.refuse(capture, 401, "unauthenticated"), "invalid");
  session.invalidate();
  assert.deepEqual([session.refused(), session.capture()], [true, null],
    "a refused token revived itself inside its own clear");
  session.adopt("fourth-token");
  assert.equal(session.capture().token, "fourth-token");
  // Another tab writes in the window behind a same-token Save, where no
  // forget had run (`#3469` core review). Adopting whatever stood took its
  // token on with the old rows standing; naming the Save's value lets the
  // session notice the replacement and clear for it instead.
  held = "fifth-token";
  session.adopt("fourth-token");
  assert.deepEqual(forgets, ["replaced", "replaced", "invalid", "replaced"],
    "an unnoticed replacement was adopted behind Save");
  assert.equal(session.capture().token, "fifth-token");
  // And behind a sign-out: a token stored meanwhile is recovered rather
  // than adopted as no token at all.
  held = "sixth-token";
  session.adopt("");
  assert.equal(forgets.at(-1), "replaced");
  assert.equal(session.capture().token, "sixth-token");
  // Another tab signing out, and storage the browser refuses altogether.
  held = "";
  assert.equal(session.recheck(), true);
  assert.equal(session.capture(), null, "an empty token went out");
  const refusedStorage = createCredentialSession(() => { throw new Error("SecurityError"); }, () => {});
  assert.equal(refusedStorage.capture(), null, "a capture threw where storage is refused");
});

test("`#3469` fold: a refused token and a noticing request send nothing, and neither spends a clear", async () => {
  const client = credentialClient();
  const refused = client.api.request("/api/v1/client-config");
  client.wire[0].resolve(invalid());
  await assert.rejects(refused, (error) => error.refusal === "invalid");
  assert.equal(client.forgets(), 1);
  // Every stray timer used to meet the same 401 here and run the whole forget
  // again, because its fresh capture's generation was current. The error is
  // stale and a named refusal both, so a watch that stops on one stops.
  await assert.rejects(client.api.request("/api/v1/channels/c/timeline"),
    (error) => error.credentialStale === true && error.refusal === "invalid" && error.refused === true);
  await assert.rejects(client.api.request("/api/v1/client-settings", { method: "PUT", body: {} }),
    (error) => error.credentialStale === true);
  assert.deepEqual([client.wire.length, client.forgets()], [1, 1],
    "a refused token reached the wire, or spent another clear");

  // The settings write that notices another tab's replacement. Its body was
  // built from an archive agreed under the old token, so it must not travel
  // under the new one; the forget's recovery makes the next request.
  const swapped = credentialClient();
  swapped.replace("new-token");
  await assert.rejects(
    swapped.api.request("/api/v1/client-settings", { method: "PUT", body: { set: [] } }),
    (error) => error.credentialStale === true && error.refusal === undefined);
  assert.deepEqual([swapped.wire.length, swapped.forgets()], [0, 1],
    "the noticing write went out under the replacement");
  const recovery = swapped.api.request("/api/v1/client-config");
  assert.equal(swapped.wire[0].init.headers.Authorization, "Bearer new-token");
  swapped.wire[0].resolve(answer(200, { ok: true }));
  assert.deepEqual(await recovery, { ok: true });
});

test("`#3469` fold: a body that drops after the credential moved answers stale, and the toggle doesn't ask again", async () => {
  const settle = () => new Promise((resolve) => setImmediate(resolve));
  // The toggle moved too, which is the part that used to bite: a raw error
  // read as an ordinary failure from the other state, so the same read went
  // again under a token the page had just replaced.
  const state = { shown: true, epoch: 0 };
  const client = credentialClient(state);
  const read = client.api.request("/api/v1/channels/c/timeline?view=flat");
  client.wire[0].resolve({ ok: true, status: 200, text: async () => {
    client.replace("new-token");
    Object.assign(state, { shown: false, epoch: 1 });
    throw new TypeError("Failed to fetch");
  } });
  await assert.rejects(read, (error) => error.credentialStale === true && error.network !== true);
  assert.deepEqual([client.wire.length, client.forgets()], [1, 1],
    "the toggle re-issued a read whose body dropped across a credential change");

  // An ordinary mid-body drop is still an ordinary failure: the toggle asks
  // again, and an abort during the body leaves as an abort, as one during the
  // fetch does.
  const ordinaryState = { shown: true, epoch: 0 };
  const ordinary = credentialClient(ordinaryState);
  const again = ordinary.api.request("/api/v1/channels/c/timeline?view=flat");
  ordinary.wire[0].resolve({ ok: true, status: 200, text: async () => {
    Object.assign(ordinaryState, { shown: false, epoch: 1 });
    throw new TypeError("Failed to fetch");
  } });
  await settle();
  assert.equal(ordinary.wire.length, 2, "an ordinary dropped body wasn't asked again");
  ordinary.wire[1].resolve(answer(200, { n: "fresh" }));
  assert.deepEqual(await again, { n: "fresh" });
  const signal = { aborted: false };
  const stopped = ordinary.api.request("/api/v1/pins", { signal });
  ordinary.wire[2].resolve({ ok: true, status: 200, text: async () => {
    signal.aborted = true;
    throw new TypeError("Failed to fetch");
  } });
  await assert.rejects(stopped,
    (error) => error.name === "AbortError" && error.network !== true && error.credentialStale !== true,
    "a body this page aborted came back as a network failure");
});

/**
 * A client on a hand-driven clock and a wire whose answers land when the test
 * says (`#3469` review). Time only moves through `advance`, which fires the
 * timers due by then in order, so a bound is tested at its exact edge on a
 * machine of any temperature. The trace names the page's `asking`, a caller's
 * own where a test puts one there, and each request as it reaches the wire.
 */
function boundedClient(state, { cancellable = true } = {}) {
  const { createApi } = SERVER_API;
  const wire = [];
  const trace = [];
  const controllers = [];
  let now = 0;
  let nextTimer = 1;
  const timers = new Map();
  const clock = {
    setTimeout: (run, ms) => {
      const handle = nextTimer++;
      timers.set(handle, { at: now + ms, run });
      return handle;
    },
    clearTimeout: (handle) => { timers.delete(handle); },
  };
  const api = createApi({
    http: { fetch: (path, init) => {
      let resolve, reject;
      const promise = new Promise((res, rej) => { resolve = res; reject = rej; });
      wire.push({ path, init, at: now, resolve, reject });
      trace.push(`wire ${path}`);
      return promise;
    } },
    clock,
    cancellation: { create: () => {
      if (!cancellable) return null;
      const controller = { signal: { aborted: false },
        abort() { controller.signal.aborted = true; } };
      controllers.push(controller);
      return controller;
    } },
  }, { token: () => "tok", credentialInvalid: () => {},
    asking: (type) => trace.push(`page ${type}`),
    systemReads: () => ({ ...state }) });
  return {
    api, wire, trace, controllers,
    now: () => now,
    /** The timers still standing, as the instants they fire at. */
    due: () => [...timers.values()].map((timer) => timer.at).sort((a, b) => a - b),
    advance(ms) {
      const until = now + ms;
      for (;;) {
        const next = [...timers.entries()].filter(([, timer]) => timer.at <= until)
          .sort((a, b) => a[1].at - b[1].at)[0];
        if (!next) break;
        timers.delete(next[0]);
        now = next[1].at;
        next[1].run();
      }
      now = until;
    },
  };
}
const settleClient = async () => { for (let i = 0; i < 20; i += 1) await Promise.resolve(); };
/** Whether `promise` has settled, without waiting for it. */
function watched(promise) {
  const state = { settled: false, value: null, error: null };
  promise.then((value) => { state.settled = true; state.value = value; },
    (error) => { state.settled = true; state.error = error; });
  return state;
}

test("`#3469` review: a replacement sent before the page gives up gets the whole bound again", async () => {
  const state = { shown: true, epoch: 0 };
  const client = boundedClient(state);
  const askedAt = [];
  const waiting = watched(client.api.within(20_000, (signal) =>
    client.api.request("/api/v1/channels/c/timeline?view=flat",
      { signal, asking: () => askedAt.push(client.now()) })));
  assert.deepStrictEqual([client.wire.length, client.due(), askedAt], [1, [20_000], [0]]);

  // Nineteen seconds in, the answer lands in the other state. What was
  // left of the overtaken request's wait isn't the replacement's bound:
  // the reader moving a switch shouldn't manufacture a timeout.
  client.advance(19_000);
  Object.assign(state, { shown: false, epoch: 1 });
  client.wire[0].resolve(ok({ n: "stale" }));
  await settleClient();
  assert.equal(client.wire.length, 2, "the overtaken read didn't go again");
  assert.deepStrictEqual(client.due(), [39_000],
    "the replacement inherited what was left of the old timer");
  assert.deepStrictEqual(askedAt, [0, 19_000],
    "the caller's asking didn't hear of the physical replacement");

  // Past where the first bound would have fired, and one second short of
  // the replacement's own: nobody has given up, and nothing is aborted.
  client.advance(19_000);
  await settleClient();
  assert.deepStrictEqual([waiting.settled, client.controllers[0].signal.aborted], [false, false],
    "the old bound fired over the replacement");

  // The toggle moves again while that one travels, so the third attempt
  // proves this is per attempt rather than one extra allowance.
  Object.assign(state, { shown: true, epoch: 2 });
  client.wire[1].resolve(ok({ n: "stale too" }));
  await settleClient();
  assert.deepStrictEqual([client.wire.length, client.due(), askedAt],
    [3, [58_000], [0, 19_000, 38_000]]);
  assert.ok(client.wire[2].path.includes("include_system=true"));
  client.advance(19_999);
  client.wire[2].resolve(ok({ n: "fresh" }));
  await settleClient();
  assert.deepStrictEqual([waiting.value, waiting.error, client.due()],
    [{ n: "fresh" }, null, []], "a replacement inside its own bound didn't land cleanly");

  // The other edge, on a fresh client: the rearmed timer is a bound and
  // not just a cleared one, and it aborts the attempt it was armed for.
  const slow = { shown: true, epoch: 0 };
  const ending = boundedClient(slow);
  const given = watched(ending.api.within(20_000, (signal) =>
    ending.api.request("/api/v1/channels/c/pins", { signal })));
  ending.advance(19_000);
  Object.assign(slow, { shown: false, epoch: 1 });
  ending.wire[0].resolve(ok({ n: "stale" }));
  await settleClient();
  ending.advance(19_999);
  await settleClient();
  assert.deepStrictEqual([given.settled, ending.controllers[0].signal.aborted], [false, false]);
  ending.advance(1);
  await settleClient();
  assert.equal(given.error.timedOut, true, "the replacement's own bound never fired");
  assert.match(given.error.message, /did not answer within 20 seconds/);
  assert.equal(ending.controllers[0].signal.aborted, true,
    "nobody kept this answer, yet the wire wasn't stopped");
  assert.equal(ending.wire[1].init.signal.aborted, true);
});

test("`#3469` review: a replacement sent after the page gave up ends at a hard bound, aborted", async () => {
  const state = { shown: true, epoch: 0 };
  const client = boundedClient(state);
  const askedAt = [];
  let kept = null;
  const waiting = watched(client.api.within(20_000, (signal) =>
    client.api.request("/api/v1/channels/c/timeline?view=flat",
      { signal, asking: () => askedAt.push(client.now()) }),
    (answer) => { kept = watched(answer); }));

  client.advance(20_000);
  await settleClient();
  assert.equal(waiting.error.timedOut, true);
  assert.ok(kept, "the abandoned handler never got the read still on the wire");
  assert.equal(client.controllers[0].signal.aborted, false,
    "the timeout aborted the attempt whose late answer somebody kept");

  // The late answer describes the other state, so the client asks again
  // with nobody waiting who could be told. That replacement doesn't
  // escape a bound altogether: the toggle's own reset read is the one
  // that matters by now, and this one mayn't spend another of the
  // server's bounds beside the poll its hold keeps away.
  client.advance(5_000);
  Object.assign(state, { shown: false, epoch: 1 });
  client.wire[0].resolve(ok({ n: "stale late" }));
  await settleClient();
  assert.deepStrictEqual([client.wire.length, client.wire[1].at, client.due(), askedAt],
    [2, 25_000, [45_000], [0, 25_000]],
    "the abandoned replacement went out unbounded, or unreported");
  assert.equal(client.controllers[0].signal.aborted, false);

  client.advance(19_999);
  await settleClient();
  assert.deepStrictEqual([kept.settled, client.controllers[0].signal.aborted], [false, false],
    "the hard bound fired early");
  client.advance(1);
  // Moved again in the same breath: an aborted replacement is stopped,
  // and stopping doesn't turn into yet another attempt.
  Object.assign(state, { shown: true, epoch: 2 });
  await settleClient();
  assert.equal(client.controllers[0].signal.aborted, true,
    "the hard bound didn't stop the wire");
  assert.equal(kept.error.timedOut, true,
    "the kept answer didn't end as the timeout it was");
  assert.deepStrictEqual([client.wire.length, client.due(), askedAt], [2, [], [0, 25_000]],
    "an aborted replacement was sent again");

  // Inside the bound it lands as an ordinary late answer does, each
  // attempt bounded in its own turn where the toggle keeps moving.
  const late = { shown: true, epoch: 0 };
  const landing = boundedClient(late);
  let answer = null;
  const first = watched(landing.api.within(20_000, (signal) =>
    landing.api.request("/api/v1/channels/c/pins", { signal }),
    (keptAnswer) => { answer = watched(keptAnswer); }));
  landing.advance(20_000);
  await settleClient();
  assert.equal(first.error.timedOut, true);
  Object.assign(late, { shown: false, epoch: 1 });
  landing.wire[0].resolve(ok({ n: "stale" }));
  await settleClient();
  assert.deepStrictEqual(landing.due(), [40_000]);
  landing.advance(19_000);
  Object.assign(late, { shown: true, epoch: 2 });
  landing.wire[1].resolve(ok({ n: "stale too" }));
  await settleClient();
  assert.deepStrictEqual([landing.wire.length, landing.due()], [3, [59_000]],
    "the second abandoned replacement inherited the first one's bound");
  landing.advance(19_999);
  landing.wire[2].resolve(ok({ n: "fresh late" }));
  await settleClient();
  assert.deepStrictEqual([answer.value, answer.error, landing.controllers[0].signal.aborted,
    landing.due()], [{ n: "fresh late" }, null, false, []],
    "a late replacement inside its bound was cut off, or left its timer standing");
});

test("`#3469` review: a platform that can't cancel still bounds every attempt", async () => {
  // The signal is how a request finds its bound, so `within` makes one
  // even where the platform hasn't got a controller. It stays off the
  // wire, where nothing would know what it was.
  const state = { shown: true, epoch: 0 };
  const client = boundedClient(state, { cancellable: false });
  let kept = null;
  const waiting = watched(client.api.within(20_000, (signal) => {
    assert.deepStrictEqual(signal, { aborted: false },
      "the read got no bound to find, because nothing could cancel it");
    return client.api.request("/api/v1/channels/c/timeline?view=flat", { signal });
  }, (answer) => { kept = watched(answer); }));
  assert.equal(client.wire[0].init.signal, undefined,
    "a signal the platform doesn't know reached the transport");
  client.advance(19_000);
  Object.assign(state, { shown: false, epoch: 1 });
  client.wire[0].resolve(ok({ n: "stale" }));
  await settleClient();
  assert.deepStrictEqual([client.wire.length, client.due()], [2, [39_000]],
    "the replacement wasn't armed again");
  assert.equal(client.wire[1].init.signal, undefined);
  client.advance(20_000);
  await settleClient();
  assert.equal(waiting.error.timedOut, true);
  assert.ok(kept);

  // After the give-up the hard bound ends the kept answer on its own,
  // since there's no abort for it to lean on.
  Object.assign(state, { shown: true, epoch: 2 });
  client.wire[1].resolve(ok({ n: "stale late" }));
  await settleClient();
  assert.deepStrictEqual([client.wire.length, client.due()], [3, [59_000]]);
  client.advance(20_000);
  await settleClient();
  assert.equal(kept.error.timedOut, true,
    "an uncancellable replacement ran on past every bound");
  assert.deepStrictEqual(client.due(), []);
});

test("`#3469` review: both askings hear of every physical attempt, the page's count first", async () => {
  const state = { shown: true, epoch: 0 };
  const client = boundedClient(state);
  const pins = (revision) => ({
    channel: { added: false, alias: null, id: "c", label: "c", writable: true },
    limit: 50, pins: [], pins_notice: "ours", revision,
    untrusted_content_notice: "channel content",
  });
  const waiting = watched(client.api.decoded("PinsResponse", "/api/v1/channels/c/pins",
    { asking: () => client.trace.push("caller") }));
  assert.deepStrictEqual(client.trace,
    ["page PinsResponse", "caller", "wire /api/v1/channels/c/pins?include_system=true"],
    "an asking landed after the wire, where the count it reads is somebody else's");

  Object.assign(state, { shown: false, epoch: 1 });
  client.wire[0].resolve(ok(pins(1)));
  await settleClient();
  // The re-issue is a read on the wire like any other. Counting only the
  // first would leave the read order describing a request whose answer
  // nobody used, and the page's count moves before the caller's asking
  // so the caller can take that attempt's number from it.
  assert.deepStrictEqual(client.trace, [
    "page PinsResponse", "caller", "wire /api/v1/channels/c/pins?include_system=true",
    "page PinsResponse", "caller", "wire /api/v1/channels/c/pins",
  ], "the replacement wasn't counted, or was counted after the caller looked");
  client.wire[1].resolve(ok(pins(2)));
  await settleClient();
  assert.deepStrictEqual([waiting.value.revision, waiting.error], [2, null]);

  // A failure overtaken goes again the same way, and an explicit ask
  // that follows no toggle is one attempt however it's asked for.
  const refusedRead = watched(client.api.decoded("PinsResponse", "/api/v1/channels/c/pins",
    { asking: () => client.trace.push("caller") }));
  Object.assign(state, { shown: true, epoch: 2 });
  client.wire[2].resolve(refused());
  await settleClient();
  assert.equal(client.wire.length, 4, "a refusal from the other state ended the read");
  assert.deepStrictEqual(client.trace.slice(6), [
    "page PinsResponse", "caller", "wire /api/v1/channels/c/pins",
    "page PinsResponse", "caller", "wire /api/v1/channels/c/pins?include_system=true",
  ]);
  client.wire[3].resolve(ok(pins(3)));
  await settleClient();
  assert.equal(refusedRead.value.revision, 3);

  const explicit = watched(client.api.request("/api/v1/channels/c/messages/m/summary",
    { asking: () => client.trace.push("caller") }));
  Object.assign(state, { shown: false, epoch: 3 });
  client.wire[4].resolve(ok({ n: "named" }));
  await settleClient();
  assert.deepStrictEqual([explicit.value, client.wire.length], [{ n: "named" }, 5],
    "a read the toggle doesn't govern was sent again");
  assert.deepStrictEqual(client.trace.slice(12),
    ["caller", "wire /api/v1/channels/c/messages/m/summary"]);
});

test("`#3469 system-messages-page`: an act capture stands for no token and a refused one, and stops where the state moves", () => {
  const { createCredentialSession } = SERVER_API;
  // No token at all: the act stands while nothing changes, and a
  // token another tab saves is noticed at the next ask, once.
  let held = "";
  const forgets = [];
  const empty = createCredentialSession(() => held, (why) => forgets.push(why));
  const signedOut = empty.captureAct();
  assert.equal(signedOut(), true, "signed-out navigation didn't stand");
  held = "new-token";
  assert.equal(signedOut(), false, "a token arriving mid-act wasn't noticed");
  assert.deepEqual(forgets, ["replaced"]);
  assert.equal(signedOut(), false, "the lost act revived once storage agreed again");
  // An act that notices the swap at its start never stands.
  held = "third-token";
  assert.equal(empty.captureAct()(), false, "the noticing act finished for the replacement");
  assert.deepEqual(forgets, ["replaced", "replaced"]);

  // A refused token stands as refused; saving it again, refusing a
  // standing one and invalidating each move the state.
  let token = "old-token";
  const session = createCredentialSession(() => token, () => {});
  const standing = session.captureAct();
  session.refuse(session.capture(), 401, "unauthenticated");
  assert.equal(standing(), false, "an invalid refusal mid-act left the act standing");
  const refused = session.captureAct();
  assert.equal(refused(), true, "a refused token's navigation didn't stand");
  session.adopt("old-token");
  assert.equal(refused(), false, "lifting the refusal left the old act standing");
  const adopted = session.captureAct();
  session.invalidate();
  assert.equal(adopted(), false, "an invalidation left the act standing");
  // A helper that noticed first: storage agrees with what the
  // session last saw by then, and only the generation remembers.
  const act = session.captureAct();
  token = "replacement";
  assert.equal(session.capture(), null, "fixture: the helper didn't notice");
  assert.equal(act(), false, "an act continued behind a helper that had forgotten");
});
