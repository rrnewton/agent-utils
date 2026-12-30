// The app page's tests: the suite's own rules, the numbers the page is tuned by, and the page's names.
//
// One feature's file of the suite tests/js/voice_page.test.mjs runs, against the fixture in
// ./fixture.mjs. Run with the rest of the suite, or alone: node --test tests/js/page/ground-rules.mjs.

import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

import { loadTool } from "../../../web/build.mjs";
import { WEB, shellScripts } from "../../../web/page_sources.mjs";

import { CHANNEL, PAGE_CODE, PAGE_SCRIPTS, PRELUDE, SCRIPT, SCRIPT_FILE, SERVER_API, TUNING_BANDS,
  brokenScript, message, newPage, showDiscord, signIn, sourceConstant, test } from "./fixture.mjs";

test("`#624 voice-page-modularity`: nothing is awaited at the top of a feature's file", () => {
  // See the loads near PRELUDE in ./fixture.mjs: a feature's tests are defined as its file loads, so
  // a test defined above a top-level await may run while the file waits there, before the helpers
  // below it exist; and the files after it would load while earlier tests run.
  const here = dirname(fileURLToPath(import.meta.url));
  const files = readdirSync(here).filter((name) => name.endsWith(".mjs") && name !== "fixture.mjs");
  assert.ok(files.length > 1, "the suite has no feature files");
  for (const name of files) {
    const lines = readFileSync(join(here, name), "utf8").split("\n");
    assert.ok(lines.some((line) => /^test\(/.test(line)), `${name} defines no test`);
    const late = lines.filter((line) => /^(?:const|let|var) \S+ = (?:\(\s*)?await\b|^await\b/.test(line));
    assert.deepStrictEqual(late, [], name);
  }
});

test("`#624 voice-page-modularity`: every page here runs the scripts the shell loads, in its order, and a control's needle is counted", async () => {
  // `#624 voice-page-modularity`: the shell loads the page's script alone; the contract's validators
  // come to it through the prelude, with the other modules.
  assert.deepStrictEqual(PAGE_SCRIPTS, [SCRIPT_FILE]);
  // The tags, not the prose: a commented-out tag loads nothing, and a version query is not the name.
  assert.deepStrictEqual(shellScripts('<!-- <script src="/old.js"></script> --><script src="/a.js?v=1"></script>'), ["a.js"]);
  assert.throws(() => shellScripts("<script>inline();</script>"), /names no local file/);
  assert.throws(() => shellScripts('<script src="//elsewhere.example/a.js"></script>'), /names no local file/);
  // A needle that occurs twice is refused unless the control says it means the first of two.
  await assert.rejects(brokenScript("if (typeof window.ResizeObserver === \"function\") {", ""), /holds 2 times, not 1/);
});

test("every number this page is tuned by stays inside a band that says what would be wrong", () => {
  for (const [name, [low, high, why]] of Object.entries(TUNING_BANDS)) {
    const value = sourceConstant(name);
    assert.ok(
      value >= low && value <= high,
      `${name} is ${value}, outside ${low}..${high}: ${why}`
    );
  }
  // The two that are a RELATION rather than a range. A default outside the offered range is a
  // width the reader cannot get back to once they have moved the handle.
  assert.ok(
    sourceConstant("MIN_READING_CH") < sourceConstant("MAX_READING_CH"),
    "the narrowest column the reader may choose is not narrower than the widest"
  );
  assert.ok(
    sourceConstant("DEFAULT_READING_CH") >= sourceConstant("MIN_READING_CH") &&
      sourceConstant("DEFAULT_READING_CH") <= sourceConstant("MAX_READING_CH"),
    "the default reading width is not one the reader is allowed to choose"
  );
  assert.ok(
    sourceConstant("MIN_DISCUSS_WIDTH") < sourceConstant("MAX_DISCUSS_WIDTH"),
    "the narrowest Discuss width the reader may drag to is not narrower than the widest"
  );
  assert.ok(
    sourceConstant("DEFAULT_DISCUSS_WIDTH") >= sourceConstant("MIN_DISCUSS_WIDTH") &&
      sourceConstant("DEFAULT_DISCUSS_WIDTH") <= sourceConstant("MAX_DISCUSS_WIDTH"),
    "the default Discuss width is not one the reader is allowed to drag to"
  );
  assert.ok(
    sourceConstant("FALLBACK_MIN_WIDTH") === sourceConstant("MIN_DISCUSS_WIDTH") &&
      sourceConstant("FALLBACK_MAX_WIDTH") === sourceConstant("MAX_DISCUSS_WIDTH") &&
      sourceConstant("FALLBACK_DEFAULT_WIDTH") === sourceConstant("DEFAULT_DISCUSS_WIDTH"),
    "the panel's fallback widths have drifted from the device setting's"
  );
  assert.ok(
    sourceConstant("MIN_DISCUSS_DOCKED_HEIGHT") < sourceConstant("MAX_DISCUSS_DOCKED_HEIGHT"),
    "the lowest docked height the reader may drag to is not less than the highest"
  );
  assert.ok(
    sourceConstant("DEFAULT_DISCUSS_DOCKED_HEIGHT") >= sourceConstant("MIN_DISCUSS_DOCKED_HEIGHT") &&
      sourceConstant("DEFAULT_DISCUSS_DOCKED_HEIGHT") <= sourceConstant("MAX_DISCUSS_DOCKED_HEIGHT"),
    "the default docked height is not one the reader is allowed to drag to"
  );
  assert.ok(
    sourceConstant("FALLBACK_MIN_DOCKED_HEIGHT") === sourceConstant("MIN_DISCUSS_DOCKED_HEIGHT") &&
      sourceConstant("FALLBACK_MAX_DOCKED_HEIGHT") === sourceConstant("MAX_DISCUSS_DOCKED_HEIGHT") &&
      sourceConstant("FALLBACK_DEFAULT_DOCKED_HEIGHT") === sourceConstant("DEFAULT_DISCUSS_DOCKED_HEIGHT"),
    "the panel's fallback docked heights have drifted from the device setting's"
  );
  // `#2263 vibe-talk-discuss-split-pane`: the drag's floor is the kept height's floor, and a
  // release collapses only below it, so a kept small pane is never collapsed by its own floor.
  assert.ok(
    sourceConstant("TIMELINE_MIN_PX") === sourceConstant("MIN_DISCUSS_TIMELINE_HEIGHT") &&
      sourceConstant("MIN_DISCUSS_TIMELINE_HEIGHT") < sourceConstant("MAX_DISCUSS_TIMELINE_HEIGHT"),
    "the timeline drag's floor has drifted from the device setting's"
  );
  assert.ok(
    sourceConstant("TIMELINE_COLLAPSE_BELOW_PX") < sourceConstant("TIMELINE_MIN_PX"),
    "a release at the timeline's own floor would collapse it"
  );
  assert.ok(
    sourceConstant("MIN_READ_STEER_WIDTH_PX") < sourceConstant("MAX_READ_STEER_WIDTH_PX"),
    "the narrowest strip the reader may drag to is not narrower than the widest"
  );
  assert.ok(
    sourceConstant("DEFAULT_READ_STEER_WIDTH_PX") >= sourceConstant("MIN_READ_STEER_WIDTH_PX") &&
      sourceConstant("DEFAULT_READ_STEER_WIDTH_PX") <= sourceConstant("MAX_READ_STEER_WIDTH_PX"),
    "the default strip width is not one the reader is allowed to drag to"
  );
  assert.ok(
    sourceConstant("MIN_TWO_COLUMN_SPLIT") < sourceConstant("MAX_TWO_COLUMN_SPLIT"),
    "the least split the reader may drag to is not less than the most"
  );
  assert.ok(
    sourceConstant("DEFAULT_TWO_COLUMN_SPLIT") >= sourceConstant("MIN_TWO_COLUMN_SPLIT") &&
      sourceConstant("DEFAULT_TWO_COLUMN_SPLIT") <= sourceConstant("MAX_TWO_COLUMN_SPLIT"),
    "the default split is not one the reader is allowed to drag to"
  );
});

test("...and the table covers EVERY constant, so a new one cannot escape by being new", () => {
  // This is the part that generalises. Pinning the constants that happened to be noticed leaves
  // the next one unpinned, and the next one is exactly where the same defect comes back.
  const declared = [...PAGE_CODE.matchAll(/^[ \t]*(?:export )?const ([A-Z][A-Z0-9_]*) = (\d+);$/gm)].map(
    (m) => m[1]
  );
  assert.ok(declared.length >= 13, `only ${declared.length} constants found — the scan is broken`);
  const unpinned = declared.filter((name) => !(name in TUNING_BANDS));
  assert.deepStrictEqual(
    unpinned,
    [],
    `the page tunes itself by ${unpinned.join(", ")} and nothing here says what value of ` +
      "them would be wrong, so widening one of them is a change no test can see"
  );
  const gone = Object.keys(TUNING_BANDS).filter((name) => !declared.includes(name));
  assert.deepStrictEqual(gone, [], `the table pins ${gone.join(", ")}, which no longer exist`);
});

// --- the page's own names, and the browser's (`#624 voice-page-modularity`) ----------------------

/**
 * The browser's globals, as the pinned TypeScript's DOM declarations name them (every `declare var`,
 * `function`, `const` and `let` in lib.dom.d.ts), and the ones the page's browsers have that those
 * declarations do not yet: `navigation`, the Navigation API (Chromium), which `historyIndex` reads.
 */
const DOM_GLOBALS = new Set([...readFileSync(join(WEB, "..", "contract", "node_modules", "typescript", "lib", "lib.dom.d.ts"),
  "utf8").matchAll(/^declare (?:var|function|const|let) (\w+)/gm)].map((found) => found[1]).concat(["navigation"]));

test("`#624 voice-page-modularity`: no top-level name of the legacy script or its prelude hides a browser global", () => {
  // A classic script's top-level function or var becomes a property of `window`, over the
  // browser's own: a `function navigation()` in voice.js replaced the Navigation API that
  // `historyIndex` reads `window.navigation` for, which only a real browser showed. The prelude's
  // constants hide a global from every unqualified reference in the page as surely.
  const ts = loadTool("typescript");
  const file = ts.createSourceFile("voice.js", SCRIPT, ts.ScriptTarget.Latest, true, ts.ScriptKind.JS);
  const names = new Set(PRELUDE ? PRELUDE.names : []);
  for (const statement of file.statements) {
    if ((ts.isFunctionDeclaration(statement) || ts.isClassDeclaration(statement)) && statement.name) names.add(statement.name.text);
    if (ts.isVariableStatement(statement)) {
      for (const declaration of statement.declarationList.declarations) {
        if (ts.isIdentifier(declaration.name)) names.add(declaration.name.text);
      }
    }
  }
  assert.ok(names.size > 650 && DOM_GLOBALS.size > 500 && DOM_GLOBALS.has("navigation") && names.has("takePairingCode"),
    "the scan found too few names to mean anything");
  // The call's `stop` now belongs to its owner and no longer hides window.stop.
  const KNOWN = new Set();
  const hiding = [...names].filter((name) => DOM_GLOBALS.has(name) && !KNOWN.has(name));
  assert.deepStrictEqual(hiding, [], `these page names hide the browser's globals of the same name: ${hiding.join(", ")}`);
  for (const name of KNOWN) assert.ok(names.has(name), `${name} no longer needs its exception: take it off the list`);
});

test("`#624 voice-page-modularity`: the bar's picker shows the selection, and a value put on it with no change chooses nothing", async () => {
  const other = { id: "1110000000000000002", label: "build noise", writable: false };
  const page = newPage();
  page.channels = [{ ...CHANNEL }, other];
  await signIn(page);
  await showDiscord(page, [message({ content: "hello" })]);
  assert.equal(page.el("discord-channel").value, CHANNEL.id);
  // A value with no change event, which no reader can make in a browser: the selection stays.
  page.el("discord-channel").value = other.id;
  assert.equal(page.pure("selectedChannelId()"), CHANNEL.id);
  // The reader's choice, with its change: the selection first, then the picker shows it.
  await page.el("discord-channel").dispatch("change");
  await page.settle();
  assert.equal(page.pure("selectedChannelId()"), other.id);
  // A channel the picker does not list, as a link can name, chooses none, as a <select> does.
  page.pure("(chooseChannel('9990000000000000009'), 0)");
  assert.deepStrictEqual([page.pure("selectedChannelId()"), page.el("discord-channel").value], ["", ""]);
});

test("`#624 voice-page-modularity`: page.pure reaches only what is still the legacy script's own, and the prelude's names only as its bindings", () => {
  const page = newPage();
  assert.equal(page.pure("selectedChannelId()"), "", "a binding of the legacy script's own was refused");
  assert.throws(() => page.pure("searchQueryTree"), /reaches searchQueryTree, which the page takes from web\/src/);
  assert.throws(() => page.pure('JSON.stringify(messageLinkRef("slack:C1:2"))'), /messageLinkRef is not defined/, "a name the navigation owner took still reaches the page");
  assert.equal(typeof page.preludeBinding("searchQueryTree"), "function");
  assert.throws(() => page.preludeBinding("selectedChannelId"), /not a name the page takes from its modules/);
});

test("`#624 voice-page-modularity`: each column keeps its own records of its older pages, reply arrows, reads, entries, pins, scroll tools, filters, lists, rows, selection, boxes, Done marks, scroll places and gatherings, reached through the column worked on", () => {
  const page = newPage();
  const same = (expression) => page.pure(expression);
  assert.equal(same("olderPages() === columns.main.older"), true, "the left column's record was not the one worked on");
  assert.equal(same("inColumn(columns.side, () => olderPages()) === columns.side.older"), true,
    "the right column's record was not the one worked on inside it");
  assert.equal(same("columns.main.older !== columns.side.older"), true, "the columns shared one record");
  // Written in one column, read in it; the other's untouched.
  same("inColumn(columns.side, () => { olderPages().cursor = 'side-cursor'; olderPages().moreAbove = true; })");
  assert.deepStrictEqual(JSON.parse(same("JSON.stringify([columns.side.older.cursor, columns.side.older.moreAbove, olderPages().cursor])")),
    ["side-cursor", true, null]);
  assert.deepStrictEqual(JSON.parse(JSON.stringify(page.preludeBinding("freshOlderPages")())),
    { moreAbove: false, cursor: null, inFlight: false, step: null, deferred: false, pendingAt: null, failedAt: null, walkEndedAt: null, walkEndedOk: false });
  // The same for its reply arrows.
  assert.equal(same("inColumn(columns.side, () => replyArrows()) === columns.side.arrows && replyArrows() === columns.main.arrows"), true);
  same("inColumn(columns.side, () => { replyArrows().held += 1; })");
  assert.deepStrictEqual(JSON.parse(same("JSON.stringify([columns.side.arrows.held, replyArrows().held])")), [1, 0]);
  assert.deepStrictEqual(JSON.parse(JSON.stringify(page.preludeBinding("freshReplyArrows")())),
    { back: null, landed: null, tap: null, settling: null, held: 0, owed: false, countsDrawn: false });
  // And its reads' state.
  assert.equal(same("inColumn(columns.side, () => loadState()) === columns.side.load && loadState() === columns.main.load"), true);
  same("inColumn(columns.side, () => { ++loadState().generation; loadState().freshness = 'slow'; })");
  assert.deepStrictEqual(JSON.parse(same("JSON.stringify([columns.side.load.generation, columns.side.load.freshness, loadState().freshness])")),
    [1, "slow", "fresh"]);
  assert.deepStrictEqual(JSON.parse(JSON.stringify(page.preludeBinding("freshLoadState")())),
    { freshness: "fresh", freshAt: 0, refreshing: false, staleReason: null, generation: 0 });
  // And entering a view.
  assert.equal(same("inColumn(columns.side, () => entryState()) === columns.side.entry && entryState() === columns.main.entry"), true);
  // Its held-read set is a set, which JSON can't carry, so its size stands
  // for it as the Done set's does below.
  assert.deepStrictEqual(JSON.parse(JSON.stringify(page.preludeBinding("freshEntryState")())),
    { threadOwed: null, threadAwaitsRead: false, heldRead: {}, readOwed: null, landing: null, backGesture: null, drill: null, drillPlaced: false });
  assert.equal(page.preludeBinding("freshEntryState")().heldRead.size, 0);
  // And its Pinned filter.
  same("inColumn(columns.side, () => { pinsView().only = true; })");
  assert.deepStrictEqual(JSON.parse(same("JSON.stringify([columns.side.pins.only, pinsView().only])")), [true, false]);
  assert.deepStrictEqual(JSON.parse(JSON.stringify(page.preludeBinding("freshPinsView")())), { only: false, drawn: "" });
  // And its scroll tools' pass.
  same("inColumn(columns.side, () => { scrollTools().held += 1; })");
  assert.deepStrictEqual(JSON.parse(same("JSON.stringify([columns.side.tools.held, scrollTools().held])")), [1, 0]);
  assert.deepStrictEqual(JSON.parse(JSON.stringify(page.preludeBinding("freshScrollTools")())), { held: 0, owed: false });
  // And its filters' hold.
  assert.equal(same("inColumn(columns.side, () => filterState()) === columns.side.filter && filterState() === columns.main.filter"), true);
  assert.deepStrictEqual(JSON.parse(JSON.stringify(page.preludeBinding("freshFilterState")())), { hold: null });
  // And what its list has drawn.
  same("inColumn(columns.side, () => { listState().backlog = 3; })");
  assert.deepStrictEqual(JSON.parse(same("JSON.stringify([columns.side.list.backlog, listState().backlog])")), [3, 0]);
  assert.deepStrictEqual(JSON.parse(JSON.stringify(page.preludeBinding("freshListState")())),
    { rowsGathered: false, outgoingKey: "", newestId: null, runRows: 0, backlog: 0 });
  // And the rows its list was drawn from: a fresh pair of lists for each column.
  assert.equal(same("columns.side.rows.messages !== columns.main.rows.messages"), true, "the columns shared one list of rows");
  assert.deepStrictEqual(JSON.parse(JSON.stringify(page.preludeBinding("freshTimelineRows")())), { messages: [], threads: [] });
  // And what it shows: the right column starts on a thread, as its swapped fields did.
  assert.equal(same("inColumn(columns.side, () => selection()) === columns.side.selection && selection() === columns.main.selection"), true);
  assert.deepStrictEqual(JSON.parse(JSON.stringify(page.preludeBinding("freshSelection")())), { view: "thread", threadId: null, thread: null, origin: "main" });
  // And its message box and what it shows as Done: a fresh empty set for each column.
  assert.equal(same("columns.side.done.archived !== columns.main.done.archived && doneState() === columns.main.done"), true);
  assert.equal(same("inColumn(columns.side, () => composerState()) === columns.side.composer"), true);
  assert.deepStrictEqual(JSON.parse(JSON.stringify([page.preludeBinding("freshComposerState")(), 0])), [{ key: "" }, page.preludeBinding("freshDoneState")().archived.size]);
  // And where its list stands: the channel list's entries of the shared lookups are the column's, the voice list's the page's.
  same("inColumn(columns.side, () => { jumpNewestWanted.discord = 3; inScrollback.discord = true; }); jumpNewestWanted.voice = 2");
  assert.deepStrictEqual(JSON.parse(same("JSON.stringify([columns.side.place, jumpNewestWanted.discord, inScrollback.discord, jumpNewestWanted.voice, inColumn(columns.side, () => jumpNewestWanted.voice)])")),
    [{ jumpWanted: 3, inScrollback: true }, false, false, 2, 2]);
  // And what is gathered in its list; and nothing is swapped through the module any more.
  assert.equal(same("inColumn(columns.side, () => gatherState()) === columns.side.gather && gatherState() === columns.main.gather"), true);
  assert.deepStrictEqual(JSON.parse(JSON.stringify(page.preludeBinding("freshGatherState")())), { gathered: null });
  assert.equal(same("typeof COLUMN_STATE"), "undefined", "a column record is still swapped through the legacy script");
  // A column put aside has been worked on and left; the one taken up has not.
  assert.deepStrictEqual(JSON.parse(same("JSON.stringify([columns.side.left, inColumn(columns.side, () => [columns.side.left, columns.main.left])])")),
    [true, [false, true]]);
});

// --- the requests module, on its own ports (`#624 voice-page-modularity`) -----------------------

/**
 * web/src/core/api on ports and dependencies a test supplies: every request it sends, every timer
 * it sets, every cancellation it makes, and every call it makes back into the page, recorded.
 * `answers` is what the transport does with each request in turn: a `{status, text}` answer, or an
 * Error to fail to reach the server with.
 */
function apiOnPorts(answers = []) {
  const record = { sent: [], timers: [], cleared: [], cancellations: [], refused: 0, asked: [] };
  const ports = {
    http: {
      fetch: async (path, init) => {
        record.sent.push({ path, init });
        const answer = answers.shift() ?? { status: 200, text: "{}" };
        if (answer instanceof Error) throw answer;
        return { status: answer.status, ok: answer.status >= 200 && answer.status < 300, text: async () => answer.text };
      },
    },
    clock: {
      setTimeout: (run, ms) => { record.timers.push({ run, ms }); return record.timers.length; },
      clearTimeout: (handle) => { record.cleared.push(handle); },
    },
    cancellation: {
      create: () => {
        const cancellation = new AbortController();
        record.cancellations.push(cancellation);
        return cancellation;
      },
    },
  };
  const server = SERVER_API.createApi(ports, {
    token: () => "tok",
    credentialInvalid: () => { record.refused += 1; },
    asking: (type) => { record.asked.push({ type, sentBefore: record.sent.length }); },
  });
  return { server, record };
}

test("`#624 voice-page-modularity`: the requests module sends through its transport port, with the token, and a body only when there is one", async () => {
  const { server, record } = apiOnPorts([{ status: 200, text: '{"a":1}' }, { status: 200, text: "" }]);
  assert.deepStrictEqual(await server.request("/api/v1/x"), { a: 1 });
  assert.equal(await server.request("/api/v1/y", { method: "POST", body: { b: 2 } }), null, "an empty answer is null");
  assert.deepStrictEqual(record.sent.map((s) => s.path), ["/api/v1/x", "/api/v1/y"]);
  assert.deepStrictEqual(record.sent[0].init, { method: "GET", headers: { Authorization: "Bearer tok" } },
    "a GET says it carries JSON, or carries a signal it was not given");
  assert.deepStrictEqual(record.sent[1].init,
    { method: "POST", headers: { Authorization: "Bearer tok", "Content-Type": "application/json" }, body: '{"b":2}' });
});

test("`#624 voice-page-modularity`: the requests module keeps the error taxonomy, and ends the device's copy only on a gone token", async () => {
  // `#3469` review: the code decides, whatever the method. A scoped 403 keeps
  // what the token may read, and a code this server never sends names nothing.
  const refusal = (status, code = "nope") => ({ status, text: JSON.stringify({ error: code, detail: "Not yours." }) });
  // `refused` is the same judgement since the fold: a 401 carrying a code this
  // server never sends isn't one, so sign-in won't blame the token for a proxy.
  for (const [status, method, code, refused, named] of [[401, "POST", "unauthenticated", 1, true],
      [401, "GET", "nope", 0, false], [403, "GET", "forbidden", 0, true],
      [403, "POST", "channel_not_writable", 0, true], [500, "GET", "nope", 0, false]]) {
    const { server, record } = apiOnPorts([refusal(status, code)]);
    const error = await server.request("/api/v1/x", { method }).then(() => null, (e) => e);
    assert.ok(error, `HTTP ${status} to a ${method} succeeded`);
    assert.equal(error.message, `HTTP ${status} ${code}: Not yours.`);
    assert.deepStrictEqual([error.status, error.code, error.detail, error.refused],
      [status, code, "Not yours.", named]);
    assert.deepStrictEqual(error.body, { error: code, detail: "Not yours." });
    assert.equal(record.refused, refused, `HTTP ${status} to a ${method}: the page's copy was dropped ${record.refused} times`);
  }
  // Not this server speaking: a proxy's page, a gateway's JSON, the network.
  const proxy = await apiOnPorts([{ status: 502, text: "<html>" }]).server.request("/x").catch((e) => e);
  assert.deepStrictEqual([proxy.message, proxy.gatewayStatus], ["vibe-talk returned non-JSON (HTTP 502)", 502]);
  const garbled = await apiOnPorts([{ status: 200, text: "<html>" }]).server.request("/x").catch((e) => e);
  assert.equal(garbled.gatewayStatus, undefined, "a garbled success was worded as a gateway's failure");
  const gateway = await apiOnPorts([{ status: 504, text: '{"message":"x"}' }]).server.request("/x").catch((e) => e);
  assert.deepStrictEqual([gateway.message, gateway.code], ["HTTP 504 error: (no detail)", "error"]);
  const unreachable = await apiOnPorts([new TypeError("Failed to fetch")]).server
    .request("/x", { method: "PUT" }).catch((e) => e);
  assert.equal(unreachable.network, true);
  assert.match(unreachable.message, /^Could not reach vibe-talk while saving your change\./);
  assert.equal(unreachable.cause.message, "Failed to fetch");
});

test("`#624 voice-page-modularity`: a decoded request is told to the page before it is sent, and a malformed answer names the type", async () => {
  const { server, record } = apiOnPorts([{ status: 200, text: '{"nope":true}' }]);
  const error = await server.decoded("ApiErrorBody", "/x").catch((e) => e);
  assert.deepStrictEqual(record.asked, [{ type: "ApiErrorBody", sentBefore: 0 }]);
  assert.equal(record.sent.length, 1, "the decoded request was told to the page but never sent");
  assert.match(error.message, /^vibe-talk returned a malformed answer — .*ApiErrorBody/);
  assert.ok(error.cause, "the contract's own sentence was dropped");
});

test("`#624 voice-page-modularity`: a request given up on by `within` times out on the clock port, aborted unless the caller keeps it", async () => {
  // Aborted: the one cancellation made, its signal handed to the request, and aborted at the limit.
  const { server, record } = apiOnPorts();
  let signal = null;
  const waited = server.within(20_000, (s) => { signal = s; return new Promise(() => {}); }).catch((e) => e);
  assert.equal(record.timers.length, 1);
  assert.equal(record.timers[0].ms, 20_000);
  assert.equal(signal, record.cancellations[0].signal, "the request was not handed the cancellation's signal");
  record.timers[0].run();
  const error = await waited;
  // `#3471`: no actor given, so the timeout names vibe-talk, the only thing asked.
  assert.deepStrictEqual([error.message, error.timedOut], ["vibe-talk did not answer within 20 seconds.", true]);
  const named = apiOnPorts();
  const namedWait = named.server.within(20_000, () => new Promise(() => {}), null, null, null, "Discord").catch((e) => e);
  named.record.timers[0].run();
  assert.equal((await namedWait).message, "Discord did not answer within 20 seconds.",
    "a channel read's own actor wasn't the one named");
  assert.equal(signal.aborted, true, "the request given up on was not aborted");
  assert.deepStrictEqual(record.cleared, [1], "the timer was not cleared");
  // Kept: the request still on the wire handed back, and the attempt given up on not
  // aborted. It does carry a signal since `#3469`, because the signal is how a request
  // the toggle re-issues finds the bound it was given, and a replacement sent after the
  // page gave up has to be abortable at its own.
  const kept = apiOnPorts();
  const still = new Promise(() => {});
  let handed = null;
  let keptSignal = null;
  const keptWait = kept.server.within(1_500, (s) => { keptSignal = s; return still; }, (answer) => { handed = answer; })
    .catch((e) => e);
  kept.record.timers[0].run();
  assert.match((await keptWait).message, /within 2 seconds/);
  assert.equal(handed, still, "the request still on the wire was not handed to the caller");
  assert.equal(keptSignal, kept.record.cancellations[0].signal,
    "a kept request wasn't handed the signal its bound is keyed by");
  assert.equal(keptSignal.aborted, false, "the attempt the caller keeps was aborted at the limit");
  // Answered in time: the answer, and the timer cleared.
  const quick = apiOnPorts();
  assert.equal(await quick.server.within(5_000, async () => "ok"), "ok");
  assert.deepStrictEqual(quick.record.cleared, [1]);
});

test("`#841 page-test-runaway-memory`: a failing equality of two elements names them, small, and never inspects the page", async () => {
  // Node's assert inspects both sides of a failing equality whole, any depth, and diffs the two texts in
  // memory that grows with the product of their lengths: two elements of a signed-in page, inspected
  // that way, once grew a test process by gigabytes. The fixture answers equality on elements itself.
  const page = newPage();
  await signIn(page);
  const [box, other] = [page.el("channel-compose-text"), page.el("api-token")];
  const started = Date.now();
  assert.throws(() => assert.equal(box, other, "two elements"), (error) =>
    error.message === "two elements" && error.actual === "<textarea#channel-compose-text>" && error.expected.startsWith("<input#api-token"));
  assert.throws(() => assert.strictEqual(box, other), /<textarea#channel-compose-text> is not <input#api-token/);
  assert.throws(() => assert.notStrictEqual(box, box), /is <textarea#channel-compose-text>/);
  assert.ok(Date.now() - started < 1000, "comparing two elements took a second or more");
  // What passes still passes: an element is itself, and is not another; plain values are untouched.
  assert.equal(box, box);
  assert.notEqual(box, other);
  assert.throws(() => assert.equal(1, 2), assert.AssertionError);
});

test("`#3207`: `within` combines a caller signal without aborting it on timeout, and the holder form stands", async () => {
  { // Stop survives: caller abort aborts the wire at once.
    const { server } = apiOnPorts();
    const caller = new AbortController();
    let wire = null;
    const waited = server.within(20_000, (s) => { wire = s;
      return new Promise((_resolve, reject) => s.addEventListener("abort", () => reject(new Error("wire aborted")))); },
      null, null, caller.signal).catch((e) => e);
    caller.abort();
    assert.equal(wire.aborted, true, "Stop did not reach the wire");
    assert.equal((await waited).message, "wire aborted");
  }
  { // Timeout aborts only its own controller.
    const { server, record } = apiOnPorts();
    const caller = new AbortController();
    const waited = server.within(20_000, () => new Promise(() => {}), null, null, caller.signal).catch((e) => e);
    record.timers[0].run();
    assert.equal((await waited).timedOut, true);
    assert.equal(caller.signal.aborted, false, "the timeout aborted the caller's walk");
  }
  { // Holder + abandoned: timeout does not abort the holder, late answer handed back.
    const { server, record } = apiOnPorts();
    const holder = new AbortController();
    const still = new Promise(() => {});
    let handed = null;
    const waited = server.within(20_000, () => still, (a) => { handed = a; }, holder).catch((e) => e);
    record.timers[0].run();
    assert.equal((await waited).timedOut, true);
    assert.equal(holder.signal.aborted, false);
    assert.equal(handed, still);
  }
});
