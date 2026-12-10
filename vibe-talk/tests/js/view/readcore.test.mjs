// Tests for web/src/view/channel/readcore.ts on its own: the timeline view built as the page
// build builds it and held directly, with fake ports and stand-in nodes (`#624
// voice-page-modularity`, mu-readcore). The page's behaviour over the same module, on the
// fixture's DOM, is tested in ../page/.

import { test } from "node:test";
import assert from "node:assert/strict";

import { moduleForTests } from "../../../web/build.mjs";

/** The channel's timeline as the page reads and draws it (web/src/view/channel/readcore.ts). */
const READCORE = await moduleForTests("src/view/channel/index.ts");

/** Minimal fake ports: every page hand the view asks for, recorded where it matters. */
function fakeDeps(overrides = {}) {
  const calls = [];
  const canon = { channel: "c", messages: [], threads: [], views: new Map(), dismissed: new Set(), hasThreads: false, scope: null };
  const deps = {
    el: (id) => ({ id, children: [], replaceChildren: () => {}, textContent: "", hidden: false }),
    selection: () => ({ view: "main", threadId: null, thread: null }),
    timelineRows: () => ({ messages: [], threads: [] }),
    olderPages: () => ({ cursor: null, moreAbove: undefined, inFlight: false }),
    loadState: () => ({ generation: 0, freshAt: 0, freshness: "fresh" }),
    listState: () => ({ newestId: null, backlog: 0 }),
    entryState: () => ({ threadOwed: null, threadAwaitsRead: false, readOwed: null }),
    doneState: () => ({ archived: new Set() }),
    selectedChannelId: () => "c",
    channelContextKey: () => "ctx",
    channelStore: { current: () => canon, open: () => {} },
    providerFacts: { threading: () => true },
    messageCache: { readMessageCache: () => null, writeMessageCache: () => {}, forgetChannelScopes: () => {} },
    restoreSavedBookmark: () => {},
    noteServerThreadHuesIn: () => {},
    knownChannel: (channel) => channel,
    viewKey: (view = "main", thread = null) => (view === "thread" ? `thread:${thread}` : view),
    reader: {
      readTimeline: async () => ({ messages: [], threads: [], dismissed: [] }),
      timelinePath: () => "/timeline",
      readReasonOf: () => null,
      olderReadReason: () => "older",
      forwardCursor: () => null,
      joinedDeltas: (pages) => pages[pages.length - 1],
      landedAnswer: () => null,
      staleAsOf: () => null,
    },
    timelineDeltaPages: 4,
    readTimeoutMs: 20000,
    isCursorRefusal: () => false,
    abandonedReads: { held: () => false, holdKey: () => "k", abandon: () => {} },
    channelReads: { claim: () => true, cursorOwed: () => false, oweCursor: () => {}, queued: () => false, payCursor: () => {} },
    queueDiscordLoad: () => {},
    loadDiscord: async () => {},
    finishDiscordLoad: async () => {},
    replayLedger: { start: () => 0, mutationAwaits: () => false },
    columnReadsSent: new Map(),
    landedReadPosition: () => ({ wasAtNewest: true, keepPosition: false }),
    landAbandonedTimelineRead: () => {},
    queuePlaceUnplaced: () => {},
    prepareSpeech: () => {},
    guardQuietly: (fn) => fn,
    settleReplays: () => {},
    setStatus: () => {},
    liveSeen: () => 0,
    liveNews: () => 0,
    readsAsked: () => 0,
    readOrderNow: () => 0,
    sentNumberOf: () => 0,
    refreshFailed: () => false,
    within: async (_ms, request) => request(undefined),
    clock: { setTimeout: () => 0, clearTimeout: () => {} },
    discordNode: () => ({}),
    threadCards: () => [],
    glom: (messages) => messages.map((m) => [m]),
    idsOf: () => [],
    rowMessages: () => [],
    hiddenEmpty: () => false,
    hidingRead: () => false,
    readFilterKeeps: () => () => true,
    gatheredParent: () => null,
    observeOutgoingMessages: () => {},
    noteArchived: () => {},
    noteFreshRead: () => {},
    noteChannelReadFailure: () => {},
    renderChannelLoading: () => {},
    backgroundRead: () => false,
    renderChannelNavigation: () => {},
    renderChannelSeam: () => {},
    renderOlderControl: () => {},
    renderScrollTools: () => {},
    renderTodoControls: () => {},
    renderChannelRows: () => {},
    setChannelFreshness: () => {},
    renderOutgoingMessages: () => {},
    channelSummary: () => "",
    channelName: () => "",
    clearChannelScreen: () => {},
    holdingReplyArrows: (draw) => draw(),
    holdingScrollTools: (draw) => draw(),
    channelReadPosition: () => ({ wasAtNewest: true, anchorId: null, anchorTop: 0, around: null }),
    renderChannelFreshness: () => {},
    preservingScroll: (mutate) => mutate(),
    columnWork: { active: () => ({}) },
    settleAfterRead: () => {},
    catchUpHeldView: () => false,
    catchUpFromAll: () => {},
    syncUnreadReplies: () => {},
    followInOtherColumn: () => {},
    keepEntryLanding: () => true,
    entryLandingMark: () => null,
    payThreadEntry: () => {},
    saveChannelScope: () => {},
    requestVisibleSummaries: () => {},
    seamsAfterMidnight: () => {},
    applySearch: () => {},
    readRunsSuspended: () => false,
    columnSteps: () => ({ column: {}, pause: () => {}, resume: () => {} }),
    inColumn: (_column, fn) => fn(),
    inOtherColumn: (fn) => fn(),
    replyTally: () => ({ threads: new Map() }),
    unseenReplies: () => 0,
    followPlacement: () => {},
    unplacedCount: () => 0,
    unplacedNext: () => 0,
    heldUnansweredRoot: () => null,
    copyLedger: {},
    removalRecord: {},
    removedAfterRead: () => false,
    ownPostStands: () => false,
    foldReadState: () => true,
    noteReplyGaps: () => {},
    noteServerPageBuild: () => {},
    renderColumns: () => {},
    threadPresenceNote: () => {},
    syncCanonDismissed: () => {},
    olderTriggerPx: 80,
    threadPresence: { note: () => {} },
    openThreadName: () => "",
    captureScroll: () => ({ pinned: true, anchor: null, top: 0 }),
    restoreScroll: () => {},
    nudge: (area, delta) => { area.scrollTop += delta; },
    toPosition: (area, top) => { area.scrollTop = top; },
    heldRowAfter: () => null,
    screensView: () => "discord",
    renderJumpNewest: () => {},
    ...overrides,
  };
  return { deps, calls, canon };
}

test("`#624 voice-page-modularity`: the timeline view refuses work after dispose, from the module alone", async () => {
  const { createTimelineView } = READCORE;
  const { deps } = fakeDeps();
  const view = createTimelineView(deps);
  view.dispose();
  view.dispose();
  await view.loadTimeline({ reason: "poll" });
  await view.loadOlderTimeline();
});

test("`#624 voice-page-modularity`: a view no page has covered draws nothing held, from the module alone", () => {
  const { createTimelineView } = READCORE;
  const { deps } = fakeDeps();
  const view = createTimelineView(deps);
  assert.deepStrictEqual(view.heldViewRows(), []);
  assert.equal(view.walkCursorOwed(), false);
  assert.equal(view.drawProjection(), false);
});

/**
 * `#2549 older-step-discarded-by-read`: an older step whose read is held open while the world
 * moves, against a stateful column record. `answer` lands the held read; the step's own record
 * (`olderRec.cursor`) is what a landed page may move, and only that.
 */
function olderHarness() {
  const olderRec = { cursor: "c1", moreAbove: true, inFlight: false, step: null, deferred: false, pendingAt: null, failedAt: null };
  const loadRec = { generation: 0, freshAt: 0, freshness: "fresh" };
  const canon = { channel: "c", messages: [], threads: [], views: new Map(), dismissed: new Set(), removed: new Set(), hasThreads: false, scope: null };
  const readPaths = [];
  const pending = [];
  let context = "ctx";
  const { deps } = fakeDeps({
    olderPages: () => olderRec,
    loadState: () => loadRec,
    channelContextKey: () => context,
    channelStore: { current: () => canon, open: () => {} },
    searchField: { open: () => false, links: () => false, query: () => "" },
    searchOffered: () => false,
    streamAttached: () => false,
    removedUpstream: () => false,
    copyLedger: { orderCopiesRead: () => {}, copyOlderThan: () => false, isPosted: () => false },
    removalRecord: { noteRemoved: () => {}, believeCarried: () => {} },
    reader: {
      readTimeline: (path) => { readPaths.push(String(path)); return new Promise((resolve) => pending.push(resolve)); },
      timelinePath: (before) => `/timeline?before=${before}`,
      readReasonOf: () => null,
      olderReadReason: () => "older",
      forwardCursor: () => null,
      joinedDeltas: (pages) => pages[pages.length - 1],
      landedAnswer: () => null,
      staleAsOf: () => null,
    },
  });
  return {
    view: READCORE.createTimelineView(deps), olderRec, loadRec, readPaths,
    setContext: (value) => { context = value; },
    answer: (payload) => {
      const resolve = pending.shift();
      assert.ok(resolve, "no held older read to answer");
      resolve({ threads: [], channel: { id: "c" }, ...payload });
    },
  };
}

test("`#2549`: a timeline read that starts while an older step is on the wire does not discard the step", async () => {
  const h = olderHarness();
  const step = h.view.loadOlderTimeline();
  assert.deepStrictEqual(h.readPaths, ["/timeline?before=c1"], "the older step did not go out");
  assert.equal(h.olderRec.inFlight, true);
  // A mutation (or delta, or poll) read starts mid-flight: starting one is exactly the
  // `++loadState().generation` every `loadTimeline` begins with.
  h.loadRec.generation += 1;
  h.answer({ messages: [], has_more: true, next_before: "c0" });
  await step;
  assert.equal(h.olderRec.cursor, "c0", "the older step was discarded: its page never landed");
  assert.equal(h.readPaths.length, 1, "the step was retried instead of landed");
  assert.equal(h.olderRec.inFlight, false);
});

test("`#2549`: an older answer for a cursor the walk no longer holds is not drawn; the step is retried once from the cursor held", async () => {
  const h = olderHarness();
  const step = h.view.loadOlderTimeline();
  // A newest read landed meanwhile and moved the walk's cursor: the held answer is stale.
  h.olderRec.cursor = "c2";
  h.answer({ messages: [], has_more: true, next_before: "cStale" });
  // The retry goes out from the cursor now held; let it land before awaiting the step.
  await new Promise((resolve) => setImmediate(resolve));
  assert.deepStrictEqual(h.readPaths, ["/timeline?before=c1", "/timeline?before=c2"], "the stale step was not retried from the held cursor");
  // While the retry is on the wire the step is still in flight: the control's busy state is
  // derived from exactly this (`olderwalks`' render: inFlight -> "Loading older messages…",
  // disabled), and a press meanwhile starts no second read from the same cursor.
  assert.equal(h.olderRec.inFlight, true, "the step reports itself done while its retry is on the wire");
  await h.view.loadOlderTimeline();
  assert.equal(h.readPaths.length, 2, "a press while the retry was on the wire sent another read");
  h.answer({ messages: [], has_more: true, next_before: "c1b" });
  await step;
  assert.equal(h.olderRec.cursor, "c1b", "the retried step's page never landed");
  assert.equal(h.olderRec.failedAt, null);
  assert.equal(h.olderRec.inFlight, false);
});

test("`#2549`: a step stale twice is shown as failed on the record, never silently idle, and not retried again", async () => {
  const h = olderHarness();
  const step = h.view.loadOlderTimeline();
  h.olderRec.cursor = "c2";
  h.answer({ messages: [], has_more: true, next_before: "cStale" });
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(h.readPaths.length, 2, "the stale step was not retried once");
  // The retry's answer is stale too: the cursor moved again while it was on the wire.
  h.olderRec.cursor = "c3";
  h.answer({ messages: [], has_more: true, next_before: "cStale2" });
  await step;
  assert.equal(h.readPaths.length, 2, "a twice-stale step was retried again");
  assert.equal(h.olderRec.cursor, "c3", "a stale page moved the walk's cursor");
  assert.equal(h.olderRec.failedAt, "c3", "the lost step is not shown on the record (the control reads it as the failed state)");
  assert.equal(h.olderRec.inFlight, false);
});

test("`#2549`: an older answer from before a channel switch is never drawn and not retried", async () => {
  const h = olderHarness();
  const step = h.view.loadOlderTimeline();
  h.setContext("other-channel");
  h.loadRec.generation += 1;
  h.answer({ messages: [], has_more: true, next_before: "c0" });
  await step;
  assert.equal(h.olderRec.cursor, "c1", "a previous channel's page moved this channel's cursor");
  assert.equal(h.readPaths.length, 1, "a step the reader left behind was retried");
  assert.equal(h.olderRec.inFlight, false);
});

test("`#624 voice-page-modularity`: the older walks mount and dispose without a page, from the module alone", () => {
  const { mountOlderWalks } = READCORE;
  const column = { searchWalk: null, searchNote: null, searched: null };
  const walks = mountOlderWalks({
    ...fakeDeps().deps,
    leftEl: (id) => ({ id, children: [], replaceChildren: () => {}, textContent: "", hidden: false, disabled: false }),
    searchField: { open: () => true, query: () => "needle", links: () => false },
    readModes: { hiding: () => false, mode: () => "show" },
    searchIdentity: (q) => q,
    searchTyped: () => true,
    filterKey: () => "filter",
    linkKindsHidden: () => [],
    authorChoosing: () => "everyone",
    pinsOnly: () => false,
    screensView: () => "discord",
    screensScreen: () => "main",
    rowDay: () => 0,
    threadPresenceAny: () => false,
    endFilterWalk: () => {},
    readerActed: () => {},
    pullFingerDown: () => false,
    sideCardsShown: () => false,
    layoutColumnsShown: () => false,
    lastPaneCurrent: () => null,
    sidePaneValue: null,
    serverSearchOwner: { state: () => ({ key: "", ticket: 0, loading: false, failed: "", hits: [], scopes: [], examined: 0, resume: null }), allChannels: () => false, schedule: () => {}, chooseAllChannels: () => {}, run: async () => {}, more: async () => {}, forget: () => {} },
    serverFactsTokenScope: () => "write",
    searchFurtherRunning: () => false,
    serverCopyOpen: () => true,
    gathering: { stop: () => {}, start: async () => {}, state: () => ({ channel: "", failed: "", state: null }) },
    repliesWalks: { current: () => null, search: () => {}, end: () => {}, holds: () => false, noteFor: () => "" },
    historyReadToStart: () => false,
    api: async () => ({}),
    channelName: () => "chan",
    channelDirectoryChannels: () => [],
    jumpToMessageLink: () => {},
    messageBody: () => ({}),
    markSearchHits: () => {},
    searchParsed: () => ({ terms: [] }),
    heldMessagesById: () => new Map(),
    keepingCardPlace: (change) => change(),
    columnWork: { active: () => column, side: () => false },
    columns: { main: column, side: { ...column, mode: "list" } },
    stillToDo: () => true,
    viewKey: (view = "main", thread = null) => (view === "thread" ? `thread:${thread}` : view),
    walkCursorOwed: () => false,
    loadOlder: async () => {},
  });
  assert.equal(typeof walks.searchKey(), "string");
  assert.equal(walks.searchOffered(), false);
  walks.dispose();
  walks.dispose();
});

