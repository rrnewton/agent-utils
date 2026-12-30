// Tests for web/src/view/shell/navigation.ts on its own: the module built as the page build builds
// it and held directly, with stand-in page state (`#624 voice-page-modularity`). The page's behaviour
// over the same factory, on the fixture's DOM, is tested in ../page/navigation.mjs and
// ../page/links.mjs. ADD this file beside the other view suites and import nothing: the runner
// collects tests/js/view/*.test.mjs by directory (check the lane's runner before landing).

import { test } from "node:test";
import assert from "node:assert/strict";

import { moduleForTests } from "../../../web/build.mjs";

const SHELL = await moduleForTests("src/view/shell/index.ts");
const NAVCORE = await moduleForTests("src/core/navigation/index.ts");
const API = await moduleForTests("src/core/api/index.ts");

/** A page stand-in: every dep a thunk over `state`, which a test moves under the factory. */
function makeNavigation(state) {
  const calls = [];
  const elements = new Map();
  const el = (id) => {
    if (!elements.has(id)) {
      const element = {
        id, scrollTop: 0, textContent: "", title: "", attrs: {}, children: [],
        focus() { calls.push(["focus", id]); }, replaceChildren: () => calls.push(["clear", id]),
        setAttribute(name, value) { this.attrs[name] = value; },
        getAttribute(name) { return this.attrs[name] ?? null; },
      };
      Object.defineProperty(element, "hidden", {
        get: () => state.hidden.has(id),
        set: (value) => { if (value) state.hidden.add(id); else state.hidden.delete(id); },
      });
      elements.set(id, element);
    }
    return elements.get(id);
  };
  const nav = SHELL.createPageNavigation({
    createBackStack: NAVCORE.createBackStack, createVisits: NAVCORE.createVisits,
    createDeepLinks: NAVCORE.createDeepLinks, createLinkJumps: NAVCORE.createLinkJumps,
    visitKey: NAVCORE.visitKey, deepLinkQuery: NAVCORE.deepLinkQuery,
    clock: { setTimeout: (run, ms) => { state.timers.push({ run, ms }); return state.timers.length; }, clearTimeout: () => {} },
    session: "test-session",
    screens: () => state.screenOwner ?? ({
      screen: () => state.screen, beforeSettings: () => state.beforeSettings ?? "main",
      helpReturn: () => state.helpReturn ?? "settings",
      setHelpReturn: (name) => { state.helpReturn = name; }, view: () => state.view,
      setView: (name) => { calls.push(["showView", name]); state.view = name; },
    }),
    root: () => el("root"),
    el, leftEl: el,
    inSide: () => state.column === "side", mainColumn: () => "main", sideColumn: () => "side",
    inColumn: (column, act) => { const held = state.column; state.column = column; try { return act(); } finally { state.column = held; } },
    sideMode: () => state.sideMode, sideThreadId: () => state.sideThread,
    selectedChannelId: () => state.channel, selection: () => state.selection,
    layoutColumns: () => state.layout === "two", layoutThreadList: () => state.layout === "list",
    layoutFit: () => true, listBefore: () => ({ layout: "one" }), sideThreadsHas: () => false,
    replyDocked: () => state.replyDocked,
    rowMenuOpen: () => null, promptsOpen: () => false, actionMenuOpen: () => false,
    closeSpeedPopover: () => { calls.push("closeSpeed"); state.hidden.add("speed-popover"); },
    setPromptsOpen: () => {}, setActionMenuOpen: () => {},
    closeDismissedPopout: () => false, focusList: () => {}, sidePane: () => "side", focusLost: () => false,
    closeSideThread: () => {},
    closeHelp: (stands) => state.closeHelp ? state.closeHelp(stands) : calls.push("closeHelp"),
    closeSettings: () => state.closeSettings ? state.closeSettings() : calls.push("closeSettings"),
    closeReply: () => calls.push("closeReply"),
    threadListBack: () => { calls.push("listBack"); if (state.onListBack) state.onListBack(); },
    // The session's scope as far as order goes; the count itself is driven
    // for real in the channel session's test and the page's arrival test,
    // since this fake's destinations restore no remembered thread.
    holdingPendingReply: (act) => { calls.push("holdReply"); try { return act(); } finally { calls.push("askReply"); } },
    // The Documents view as the page wires it (`#1082 documents-back-chain`): an
    // open chain `state.docs` (keys, current last); opening over one pushes,
    // closing pops one step. `documentDepth` omitted where a test says unwired.
    documentOpen: () => state.docs.length > 0,
    ...(state.noDocDepth ? {} : { documentDepth: () => state.docs.length }),
    closeDocument: () => { calls.push("closeDocument"); state.docs.pop(); },
    documentOutlineOpen: () => state.outline === true,
    closeDocumentOutline: () => { calls.push("closeOutline"); const was = state.outline === true; state.outline = false; return was; },
    openDocument: (key) => { calls.push(["openDocument", key]); state.view = "docs"; state.docs.push(key); },
    leaveThread: () => calls.push("leaveThread"),
    showScreen: (name, stands) => {
      calls.push(["showScreen", name]);
      if (state.showScreen) return state.showScreen(name, stands);
      state.screen = name; if (state.onShowScreen) state.onShowScreen(name); return true;
    },
    showHelp: (entry) => { calls.push(["showHelp", entry]); if (state.showHelp) state.showHelp(entry); else state.screen = "help"; },
    helpEntries: () => [], threadListOffered: () => true, threadStillKnown: () => true, threading: () => true,
    chooseView: (which) => { calls.push(["chooseView", which]); if (state.onChooseView) state.onChooseView(which); },
    selectSideThread: (id) => calls.push(["sideThread", id]),
    openThreadFromList: (id) => calls.push(["threadFromList", id]),
    chooseOneColumn: (choice) => calls.push(["oneColumn", choice.view]),
    defaultChannelView: () => "main", threadsOfChannel: () => [], threadIdOf: (thread) => thread.id,
    token: () => state.token ?? "tok", channels: () => [{ id: "C1" }], chooseChannel: () => {},
    viewKey: () => "main", viewsHas: () => true, readsBusy: () => false, readsStarted: () => 1,
    seekMessage: async (target, land, openAll) => { calls.push(["seek", target]); state.seekOpensAll = openAll ? openAll() : null; if (state.landSeek) land(); },
    rowHolding: () => state.row ?? null, answeredElsewhere: () => state.elsewhere === true,
    readerActive: () => state.readerActive === true,
    startReadingMessage: (id) => calls.push(["startReading", id]),
    noteReadJump: (info) => calls.push(["readJumpTiming", info]),
    nowMs: () => (state.nowMs = (state.nowMs ?? 1000) + 7),
    providerNameOf: () => "discord", providerName: () => "discord", threadOf: () => null,
    setStatus: (text) => calls.push(["status", text]), showError: (text) => calls.push(["error", text]),
    guardQuietly: (run) => (...args) => run(...args), settleFocus: () => calls.push("settleFocus"),
    closeQuickReply: () => calls.push("closeQuickReply"), replyOnScreen: () => false,
    setLinkedMark: (channel, id) => { if (state.markModel) { state.mark = { channel, id }; calls.push(["mark", channel, id]); } },
    // `#2270`: the linked mark's owner, wired only where a test asks, as a host may leave it unwired.
    ...(state.markModel ? {
      linkedMark: () => state.mark,
      putOutLinkedMark: () => { state.mark = null; calls.push(["markOut"]); },
    } : {}),
    cardsCycle: () => state.cardsCycle === true,
    sideCardsUp: () => state.sideCards === true,
    channelInSight: () => state.column === "side" ? state.sideInSight !== false : state.transcripts !== true && state.layout !== "list",
    rowShown: () => true, visibleList: () => state.visibleList ?? { children: state.listRows ?? [] },
    rowOnScreen: () => true,
    openReadRun: () => {}, setSearchOpen: () => {},
    finishPackSlide: () => {}, headOfList: () => 0, renderScrollTools: () => {},
    revealRow: (_row, center) => { (state.reveals ??= []).push(center); },
    toPosition: (area, top) => { area.scrollTop = top; },
    idsOf: () => [], inAppLinksOn: () => true, channelLabel: (channel) => channel, renderedText: () => "x",
    inThisColumn: (act) => act, captureScroll: () => state.capture ?? ({ pinned: true, anchor: null, top: 0 }),
    listPlaceTop: () => 0, sideShowing: () => false,
    restoreScroll: (place) => calls.push(["restore", place]), scrollToNewest: () => {},
    bumpReplyJump: () => {}, settleUiState: () => {},
    // `#2261`: wired only where a test asks, as a host may leave it unwired.
    ...(state.leaveLanding ? { leaveLanding: () => calls.push("leaveLanding") } : {}),
    viewRestored: () => false, stopDiscordPolling: () => {}, storedOpenInView: () => "flat",
    toggleModePopup: () => calls.push("toggleModePopup"),
    modePopupOpen: () => state.modePopup === true,
    closeModePopup: () => { state.modePopup = false; calls.push("closeModePopup"); },
    transcriptsOpen: () => state.transcripts === true,
    closeTranscripts: () => { state.transcripts = false; calls.push("closeTranscripts"); },
    transcriptDayOpen: () => state.transcriptDay === true,
    closeTranscriptDay: () => { state.transcriptDay = false; calls.push("closeTranscriptDay"); },
    loadDiscord: async (options) => { calls.push(["loadDiscord", options]); if (state.onLoad) state.onLoad(options); return state.loadAnswer ?? true; },
    readSideColumn: async (reason, since) => { calls.push(["readSide", reason, since]); return state.sideAnswer ?? true; },
    captureCredential: () => state.captureCredential?.(),
    captureCredentialAct: () => (state.captureCredentialAct ?? state.captureCredential)?.(),
    scheduleDiscordPoll: () => calls.push("schedulePoll"),
    putDockedReplyAway: () => {}, gatherState: () => state.gather, listState: () => state.list,
    dropReplyArrowTap: () => {}, applyChannelProvider: () => {}, rememberActiveChannel: () => {},
    rememberChannelDraft: () => {}, openChannelView: () => {}, forgetThreadPresence: () => {},
    timelineRows: () => state.rows, clearChannelContexts: () => {}, restoreThreadHues: () => {},
    seedServerThreadHues: async () => {}, restoreChannelComposer: () => {}, olderPages: () => state.older,
    payReadCursor: () => {}, renderOlderControl: () => {}, loadState: () => state.load,
    hydrateChannelScope: () => false, renderChannelFreshness: () => {}, saveUiState: () => {},
    pinsOnly: () => false, ensurePins: () => {}, renderChannelRows: () => {},
    resetSideColumn: () => {}, renderColumns: () => {}, startChannelStream: () => {},
    viewScroll: () => ({ leave: () => {}, enter: () => state.viewTop }), atBottom: () => false,
    viewMark: () => state.viewMark, setViewMark: () => {}, holdChannelPlace: () => {},
    placePostCard: () => {}, syncDocumentsSelector: () => calls.push("syncModeSelector"), syncDiscussView: () => {},
    forgetJumpNewest: () => {}, dismissStatus: () => {},
    readAloudOwner: () => ({ nowPlaying: null, pendingRead: null, readingMode: false, stopReading: () => calls.push("stopReading") }),
    renderCallControls: () => {}, renderControlBar: () => {}, renderChannelNavigation: () => {},
    placeChipsOverComposer: () => {},
    writeClipboardText: async () => true, copiedRefusedText: () => "refused", pullWaitMs: () => 0,
    delay: async () => {}, userActivation: () => null, locationSearch: () => state.search,
    locationOrigin: () => "https://example.test", locationPathname: () => "/",
    navigationIndex: () => 0, historyPort: () => state.history, layoutRestoring: () => false,
  });
  return { nav, calls, elements };
}

const freshState = () => ({
  screen: "main", view: "discord", channel: "C1", layout: "one", sideMode: "cards", sideThread: null,
  docs: [], noDocDepth: false,
  selection: { view: "main", threadId: null, origin: null }, replyDocked: false,
  gather: { gathered: { parent: "m1" } }, list: { rowsGathered: true, newestId: "m9" },
  rows: { messages: [{ id: "m1" }], threads: [{ id: "t1" }] }, older: { moreAbove: true, cursor: "c" },
  load: { freshAt: 9, freshness: "stale" }, viewTop: null, viewMark: undefined,
  hidden: new Set(["speed-popover", "dismissed-send-popout"]), timers: [], search: "",
  history: { state: null, replaced: [], replaceState(state, _title, url) { this.replaced.push(url); } },
});

test("`#624` shell navigation: backLevels puts the thread, then a docked reply, first-opened first", () => {
  const state = freshState();
  state.selection = { view: "thread", threadId: "T1", origin: "main" };
  state.replyDocked = true;
  const { nav } = makeNavigation(state);
  assert.deepStrictEqual(nav.backLevels(), ["thread", "reply"]);
  assert.deepStrictEqual(nav.channelPlace(), {
    screen: "main", channel: "C1", layout: "one", view: "thread", thread: "T1", origin: "main", side: null,
  });
});

test("`#624` shell navigation: with nothing noted, Ctrl/Cmd+[ closes the top level as Esc does", () => {
  const state = freshState();
  state.selection = { view: "thread", threadId: "T1", origin: "main" };
  const { nav, calls } = makeNavigation(state);
  assert.equal(nav.placeFromKeyboard(-1), true);
  assert.deepStrictEqual(calls.filter((call) => call === "leaveThread"), ["leaveThread"]);
});

test("`#1082 documents-back-chain`: the chain's depth is its levels, menus on top; unwired, one document is one level", () => {
  const state = freshState();
  state.view = "docs";
  state.docs = ["doc-a", "doc-b"];
  state.hidden.delete("speed-popover");
  const { nav, calls } = makeNavigation(state);
  assert.deepStrictEqual(nav.backLevels(), ["document", "document", "menu:pace"],
    "two open documents are not two levels, or a menu is not on top of them");
  nav.documentBack();
  assert.deepStrictEqual(calls.filter((call) => call === "closeSpeed"), ["closeSpeed"],
    "Back did not close the menu first");
  assert.deepStrictEqual(state.docs, ["doc-a", "doc-b"], "closing the menu popped a document too");
  const unwired = freshState();
  unwired.view = "docs";
  unwired.docs = ["doc-a", "doc-b"];
  unwired.noDocDepth = true;
  assert.deepStrictEqual(makeNavigation(unwired).nav.backLevels(), ["document"],
    "without the depth wired, an open document is not its one old level");
});

test("`#1038 documents-outline-popup`: the open outline is a menu level on top, and Back closes it before the document", () => {
  const state = freshState();
  state.view = "docs";
  state.docs = ["doc-a"];
  state.outline = true;
  const { nav, calls } = makeNavigation(state);
  assert.deepStrictEqual(nav.backLevels(), ["document", "menu:outline"],
    "the open outline is not a level on top of its document");
  nav.documentBack();
  assert.deepStrictEqual(calls.filter((call) => call === "closeOutline"), ["closeOutline"],
    "Back did not close the outline first");
  assert.deepStrictEqual(state.docs, ["doc-a"], "closing the outline popped a document too");
  assert.equal(state.outline, false, "the outline stayed open after Back");
});

test("`#3359 vibe-talk-mode-popup`: the open mode list is a menu level, and Back closes it alone", () => {
  const state = freshState();
  state.selection = { view: "thread", threadId: "T1", origin: "main" };
  state.modePopup = true;
  const { nav, calls } = makeNavigation(state);
  assert.deepStrictEqual(nav.backLevels(), ["thread", "menu:mode"],
    "the mode popup is not a level on top of the thread under it");
  assert.equal(nav.closeOpenMenu("menu:mode"), true);
  assert.equal(state.modePopup, false);
  assert.equal(state.view, "discord", "closing the popup changed the mode");
  assert.ok(calls.some((call) => Array.isArray(call) && call[0] === "focus" && call[1] === "view-switch"),
    "closing the popup did not give the focus back to its button");
  assert.equal(nav.closeOpenMenu("menu:mode"), false, "a closed popup still takes an Escape");
  // Transcripts is a level over the thread it opened over, the popup above that: one
  // Back leaves Transcripts and finds the thread still there, and the place key
  // takes the same top level rather than walking the channel underneath.
  state.transcripts = true;
  state.replyDocked = true;
  assert.deepStrictEqual(nav.backLevels(), ["thread", "reply", "transcripts"],
    "Transcripts is not the top channel level");
  state.modePopup = true;
  assert.deepStrictEqual(nav.backLevels(), ["thread", "reply", "transcripts", "menu:mode"],
    "a menu is not above Transcripts");
  nav.closeBackLevel("menu:mode");
  assert.equal(state.transcripts, true, "closing the popup left Transcripts too");
  assert.equal(nav.placeFromKeyboard(1), true);
  assert.equal(state.transcripts, true, "forward walked the channel under Transcripts");
  assert.ok(calls.some((call) => Array.isArray(call) && call[1] === "Nothing to go forward to."),
    "forward over Transcripts said nothing");
  assert.equal(nav.placeFromKeyboard(-1), true);
  assert.equal(state.transcripts, false, "the place key didn't leave Transcripts first");
  assert.equal(state.replyDocked, true, "leaving Transcripts closed the reply under it");
  assert.deepStrictEqual(nav.backLevels(), ["thread", "reply"]);
  // An open day is one level more, as each open document is: the place key and
  // Back find the index first, and only the next one leaves Transcripts.
  state.transcripts = true;
  state.transcriptDay = true;
  assert.deepStrictEqual(nav.backLevels(), ["thread", "reply", "transcripts", "transcript-day"],
    "an open day is not a level over the index");
  assert.equal(nav.placeFromKeyboard(-1), true);
  assert.equal(state.transcriptDay, false, "the place key skipped the index");
  assert.equal(state.transcripts, true, "closing the day left Transcripts too");
  state.transcriptDay = true;
  nav.closeBackLevel("transcript-day");
  assert.equal(state.transcriptDay, false);
  assert.equal(state.transcripts, true, "Back from a day left Transcripts");
  nav.closeBackLevel("transcripts");
  assert.equal(state.transcripts, false);
  assert.deepStrictEqual(calls.filter((call) => call === "leaveThread"), [],
    "a Back from Transcripts closed the thread underneath");
  assert.ok(calls.includes("settleFocus"), "leaving Transcripts left the focus on a hidden view");
});

test("`#1082 documents-back-chain`: channel -> document is a jump, a second document stacks over it, and Back walks both steps home", async () => {
  const state = freshState();
  const { nav, calls } = makeNavigation(state);
  nav.jumpToDocumentLink("doc-a");
  assert.equal(state.view, "docs", "the jump did not open the document");
  assert.equal(nav.linkJumps.top()?.doc, "doc-a", "the jump does not carry its document");
  assert.deepStrictEqual(nav.backLevels(), ["jump"], "the document is a level beside its jump, not the jump's own");
  // A second document opened through the view's open path: one more level.
  state.docs.push("doc-b");
  assert.deepStrictEqual(nav.backLevels(), ["jump", "document"]);
  // Back (the button takes documentBack, the gesture closes the same levels):
  // the document step first, still reading A, still in Documents.
  nav.documentBack();
  assert.deepStrictEqual(state.docs, ["doc-a"], "the first Back did not return to the first document");
  assert.equal(state.view, "docs");
  assert.deepStrictEqual(nav.backLevels(), ["jump"]);
  // Back again: the jump, to the channel the reader came from.
  nav.documentBack();
  for (let i = 0; i < 10; i += 1) await Promise.resolve();
  assert.equal(state.view, "discord", "the second Back did not return to the channel's view");
  assert.deepStrictEqual(state.docs, [], "returning to the channel left a document open");
  assert.equal(nav.linkJumps.top(), undefined, "the returned jump is still taken");
  assert.deepStrictEqual(nav.backLevels(), []);
  assert.ok(calls.some((call) => Array.isArray(call) && call[0] === "status" && call[1] === "Back where you were."),
    "the return did not put the reader back on their spot");
});

test("`#1082 documents-back-chain`: list -> document -> Back is the list's own step, no jump taken", () => {
  const state = freshState();
  state.view = "docs";
  state.docs = ["doc-a"];
  const { nav, calls } = makeNavigation(state);
  assert.deepStrictEqual(nav.backLevels(), ["document"]);
  nav.documentBack();
  assert.deepStrictEqual(calls.filter((call) => call === "closeDocument"), ["closeDocument"]);
  assert.deepStrictEqual(state.docs, [], "Back from a list-opened document did not reach the list");
  assert.equal(nav.linkJumps.top(), undefined, "a list open was taken for a jump");
});

test("`#624` shell navigation: syncDeepLinkAddress writes the standing place's query once", () => {
  const state = freshState();
  const { nav } = makeNavigation(state);
  nav.syncDeepLinkAddress();
  assert.deepStrictEqual(state.history.replaced, ["/?c=C1&v=main"]);
  state.search = "?c=C1&v=main";
  nav.syncDeepLinkAddress();
  assert.equal(state.history.replaced.length, 1, "an address already saying this is not written again");
});

test("`#624` shell navigation: changing channel clears the old channel's records and reads the new one", async () => {
  const state = freshState();
  const { nav, calls } = makeNavigation(state);
  await nav.changeSelectedChannel();
  assert.deepStrictEqual(state.rows, { messages: [], threads: [] });
  assert.deepStrictEqual(state.older, { moreAbove: false, cursor: null });
  assert.deepStrictEqual(state.load, { freshAt: 0, freshness: "fresh" });
  assert.equal(state.gather.gathered, null);
  assert.deepStrictEqual(calls.filter((call) => Array.isArray(call) && call[0] === "loadDiscord"),
    [["loadDiscord", { reason: "enter" }]]);
  calls.length = 0;
  await nav.readEnteredChannel(true);
  assert.deepStrictEqual(calls, [
    ["loadDiscord", { keepPosition: true, reason: "visible" }],
    ["readSide", "visible", 1],
    "schedulePoll",
  ]);
  nav.pressViewSwitch();
  assert.equal(calls.at(-1), "toggleModePopup", "a press did something other than open the popup");
});

test("`#624` shell navigation: showView swaps the panes and names the view now up", () => {
  const state = freshState();
  state.view = "voice";
  const { nav, calls, elements } = makeNavigation(state);
  nav.showView("discord");
  // `#2283`: the pane up is named on the root beside the panes' own `hidden`.
  assert.equal(elements.get("root").attrs["data-pane"], "discord", "showView did not name the pane on the root");
  assert.equal(state.view, "discord");
  assert.deepStrictEqual(calls.filter((call) => Array.isArray(call) && call[0] === "showView"),
    [["showView", "discord"]]);
  assert.equal(elements.get("pane-discord").hidden, false, "the channel pane did not come up");
  assert.equal(elements.get("pane-voice").hidden, true, "the call pane stayed up");
  // `#3359`: the selector names the mode on the button, so showView only has to ask it.
  assert.ok(calls.includes("syncModeSelector"), "showView did not sync the mode button");
  // A return restores the captured mark whole, anchorId included, so a redrawn
  // row can be re-found by its message id.
  const anchor = { id: "row" };
  state.viewTop = 120;
  state.viewMark = { pinned: false, anchor, anchorId: "m1", top: 44 };
  calls.length = 0;
  nav.showView("discord");
  assert.deepStrictEqual(calls.filter((call) => Array.isArray(call) && call[0] === "restore"),
    [["restore", { pinned: false, anchor, anchorId: "m1", top: 44 }]],
    "the returning restore did not pass the captured mark through whole");
  nav.showView("docs");
  assert.equal(elements.get("root").attrs["data-pane"], "docs", "a second switch did not rename the pane");
  assert.equal(elements.get("pane-docs").hidden, false, "the documents pane did not come up");
});

test("`#1959 vibe-talk-reader-one-click-jump`: the decision starts a read only for an active reader, a landed message, and a current jump", () => {
  const plan = SHELL.shouldStartReadingAfterJump;
  assert.equal(plan({ readerActive: true, messageId: "m1", landed: true, current: true }), true);
  assert.equal(plan({ readerActive: false, messageId: "m1", landed: true, current: true }), false,
    "reader off must keep the old link behaviour");
  assert.equal(plan({ readerActive: true, messageId: null, landed: true, current: true }), false);
  assert.equal(plan({ readerActive: true, messageId: "", landed: true, current: true }), false);
  assert.equal(plan({ readerActive: true, messageId: "m1", landed: false, current: true }), false,
    "a message the walk never landed is not read");
  assert.equal(plan({ readerActive: true, messageId: "m1", landed: true, current: false }), false,
    "a jump the reader backed out of does not start a read");
});

test("`#1959`: one click with the reader on lands, then starts reading that message, with timing logged", async () => {
  const state = freshState();
  state.readerActive = true;
  state.landSeek = true;
  state.row = { className: "" };
  const { nav, calls } = makeNavigation(state);
  await nav.jumpToMessageLink({ service: "discord", channel: "C1", message: "m42", thread: null });
  assert.deepStrictEqual(calls.filter((call) => Array.isArray(call) && call[0] === "startReading"),
    [["startReading", "m42"]], "the landed message was not handed to the reader");
  const timing = calls.filter((call) => Array.isArray(call) && call[0] === "readJumpTiming");
  assert.equal(timing.length, 1, "click-to-reading-start timing was not logged");
  assert.equal(timing[0][1].id, "m42");
  assert.ok(timing[0][1].ms >= 0, "timing must be a duration");
});

test("`#1959`: one click with the reader off jumps exactly as before and starts nothing", async () => {
  const state = freshState();
  state.readerActive = false;
  state.landSeek = true;
  state.row = { className: "" };
  const { nav, calls } = makeNavigation(state);
  await nav.jumpToMessageLink({ service: "discord", channel: "C1", message: "m42", thread: null });
  assert.deepStrictEqual(calls.filter((call) => Array.isArray(call) && call[0] === "seek"), [["seek", "m42"]]);
  assert.deepStrictEqual(calls.filter((call) => Array.isArray(call) && call[0] === "startReading"), []);
});

test("`#1959`: a target the walk cannot land (not yet loaded, never arrives) starts no read", async () => {
  const state = freshState();
  state.readerActive = true;
  state.landSeek = false;
  state.row = null;
  const { nav, calls } = makeNavigation(state);
  await nav.jumpToMessageLink({ service: "discord", channel: "C1", message: "m404", thread: null });
  assert.deepStrictEqual(calls.filter((call) => Array.isArray(call) && call[0] === "startReading"), []);
});

test("`#2080 vibe-talk-summary-link-stays-in-view`: an in-place jump to a thread reply from All stays in All", async () => {
  const state = freshState();
  state.selection = { view: "flat", threadId: null, origin: null };
  state.landSeek = true;
  state.row = { className: "" };
  const { nav, calls } = makeNavigation(state);
  await nav.jumpToMessageInPlace({ service: "discord", channel: "C1", message: "m42", thread: "T1" });
  assert.deepStrictEqual(calls.filter((call) => Array.isArray(call) && call[0] === "seek"), [["seek", "m42"]],
    "the reply was not sought in place");
  assert.deepStrictEqual(calls.filter((call) => Array.isArray(call) && call[0] === "oneColumn"), [],
    "the jump opened a thread over All");
});

test("`#3225 vibe-talk-discuss-summary-links`: an unheld message of the open thread is sought in the thread, never by opening All", async () => {
  const state = freshState();
  state.selection = { view: "thread", threadId: "T1", origin: "flat" };
  // The owner's case: the summary covers 53 messages, the thread on screen holds a
  // window of them, and the cited one stands older than that window — held nowhere,
  // which answeredElsewhere calls elsewhere. The link itself says which thread it
  // is in, and it's this one.
  state.elsewhere = true;
  state.landSeek = false;
  state.row = null;
  const { nav, calls } = makeNavigation(state);
  await nav.jumpToMessageInPlace({ service: "slack", channel: "C1", message: "m42", thread: "T1" });
  assert.deepStrictEqual(calls.filter((call) => Array.isArray(call) && call[0] === "seek"), [["seek", "m42"]]);
  assert.equal(state.seekOpensAll, false, "the seek was told to open All for this thread's own message");
  assert.deepStrictEqual(calls.filter((call) => Array.isArray(call) && call[0] === "oneColumn"), [],
    "the jump changed the place");
});

test("`#2261 vibe-talk-summary-link-back-race`: Back ends the undone jump's landing in its own task, before it puts the reader back", async () => {
  const state = freshState();
  state.selection = { view: "flat", threadId: null, origin: null };
  state.landSeek = true;
  state.row = { className: "" };
  state.leaveLanding = true;
  // The reader's eye is on m1 at 120px when they tap; the jump lands elsewhere.
  const eye = { getAttribute: (name) => (name === "data-context-id" ? "m1" : null), className: "" };
  state.capture = { pinned: false, anchor: eye, top: 120 };
  state.listRows = [eye];
  const { nav, calls } = makeNavigation(state);
  await nav.jumpToMessageInPlace({ service: "discord", channel: "C1", message: "m42", thread: "T1" });
  assert.deepStrictEqual(calls.filter((call) => call === "leaveLanding"), [], "the landing was ended by the jump itself");
  calls.length = 0;
  nav.returnFromLinkJump();
  // In Back's own task: the landing is over before any wait the return makes, so
  // its next re-assert frame cannot land the row the reader is leaving again.
  assert.deepStrictEqual(calls.filter((call) => call === "leaveLanding"), ["leaveLanding"],
    "Back did not end the undone jump's landing at once");
  for (let i = 0; i < 20; i += 1) await Promise.resolve();
  const order = calls.filter((call) => call === "leaveLanding" || (Array.isArray(call) && call[0] === "restore"));
  assert.deepStrictEqual(order.map((call) => (Array.isArray(call) ? call[0] : call)), ["leaveLanding", "restore"],
    "the landing was not ended before the reader was put back");
  assert.equal(order[1][1].anchor, eye, "the return did not put back the row the reader was on");
  assert.equal(order[1][1].top, 120, "the return did not put the row back at its height");
  // Unwired (a host without landings): Back still returns, and nothing throws.
  const bare = freshState();
  bare.selection = { view: "flat", threadId: null, origin: null };
  bare.landSeek = true;
  bare.row = { className: "" };
  bare.capture = { pinned: false, anchor: eye, top: 120 };
  bare.listRows = [eye];
  const plain = makeNavigation(bare);
  await plain.nav.jumpToMessageInPlace({ service: "discord", channel: "C1", message: "m42", thread: "T1" });
  plain.nav.returnFromLinkJump();
  for (let i = 0; i < 20; i += 1) await Promise.resolve();
  assert.ok(plain.calls.some((call) => Array.isArray(call) && call[0] === "restore"), "unwired, Back no longer returned");
});

test("`#2815 vibe-talk-draft-jump-pushes-back`: a jump's return puts the floating quick reply away before restoring, and settles focus after", async () => {
  const state = freshState();
  state.selection = { view: "flat", threadId: null, origin: null };
  state.landSeek = true;
  state.row = { className: "" };
  const eye = { getAttribute: (name) => (name === "data-context-id" ? "m1" : null), className: "" };
  state.capture = { pinned: false, anchor: eye, top: 120 };
  state.listRows = [eye];
  const { nav, calls } = makeNavigation(state);
  await nav.jumpToMessageInPlace({ service: "discord", channel: "C1", message: "m42", thread: "T1" });
  calls.length = 0;
  nav.returnFromLinkJump();
  assert.equal(calls[0], "closeQuickReply", "the quick reply was not put away as the return began");
  for (let i = 0; i < 20; i += 1) await Promise.resolve();
  const order = calls.filter((call) => call === "closeQuickReply" || call === "settleFocus" ||
    (Array.isArray(call) && call[0] === "restore")).map((call) => (Array.isArray(call) ? call[0] : call));
  assert.deepStrictEqual(order, ["closeQuickReply", "restore", "settleFocus"],
    "the return did not close the quick reply, restore the spot, then settle focus");
});

test("`#2815 vibe-talk-draft-jump-pushes-back`: a Draft jump starts no read, sets no Linked mark and says no linked status, where a link jump does all three", async () => {
  const state = freshState();
  state.selection = { view: "flat", threadId: null, origin: null };
  state.landSeek = true;
  state.row = { className: "" };
  state.readerActive = true;
  state.markModel = true;
  state.mark = { channel: "C1", id: "m1" };
  const eye = { getAttribute: (name) => (name === "data-context-id" ? "m1" : null), className: "" };
  state.capture = { pinned: false, anchor: eye, top: 120 };
  state.listRows = [eye];
  const { nav, calls } = makeNavigation(state);
  const stands = await nav.jumpToMessageLink({ service: "discord", channel: "C1", message: "m42", thread: "T1" }, null,
    { readStart: false, linked: false });
  assert.equal(stands, true, "the Draft jump did not stand");
  assert.deepStrictEqual(calls.filter((call) => Array.isArray(call) && call[0] === "startReading"), [],
    "the Draft jump started reading over its box");
  assert.deepStrictEqual(calls.filter((call) => Array.isArray(call) && call[0] === "mark"), [],
    "the Draft jump set the Linked mark");
  assert.deepStrictEqual(state.mark, { channel: "C1", id: "m1" }, "the Draft jump moved the standing mark");
  assert.deepStrictEqual(calls.filter((call) => Array.isArray(call) && call[0] === "status" && /linked/.test(call[1])), [],
    "the Draft jump spoke as a link");
  assert.ok(nav.backLevels().includes("jump"), "the Draft jump took no jump level");

  // The drawn-message entry lands in place with the same side effects off.
  calls.length = 0;
  const drawnStands = await nav.jumpToDrawnMessage({ service: "discord", channel: "C1", message: "m42", thread: "T1" });
  assert.equal(drawnStands, true, "the drawn Draft jump did not stand");
  assert.deepStrictEqual(calls.filter((call) => Array.isArray(call) && call[0] === "seek"), [["seek", "m42"]],
    "the drawn Draft jump did not seek its message");
  assert.deepStrictEqual(calls.filter((call) => Array.isArray(call) && (call[0] === "mark" || call[0] === "startReading")), [],
    "the drawn Draft jump carried a link side effect");
});

test("`#2815 vibe-talk-draft-jump-pushes-back`: the thread jump arrives as a :thread: link does, in two columns and in one", async () => {
  const two = freshState();
  two.selection = { view: "flat", threadId: null, origin: null };
  two.layout = "two";
  two.sideMode = "cards";
  two.capture = { pinned: true, anchor: null, top: 0 };
  const twoNav = makeNavigation(two);
  assert.equal(await twoNav.nav.jumpToThread("C1", "T1"), true, "the two-column thread jump did not stand");
  assert.ok(twoNav.nav.backLevels().includes("jump"), "the two-column thread jump took no jump level");
  assert.deepStrictEqual(twoNav.calls.filter((call) => Array.isArray(call) && call[0] === "status" && /linked/.test(call[1])), [],
    "the thread Draft jump spoke as a link");

  const one = freshState();
  one.selection = { view: "flat", threadId: null, origin: null };
  one.capture = { pinned: true, anchor: null, top: 0 };
  const oneNav = makeNavigation(one);
  assert.equal(await oneNav.nav.jumpToThread("C1", "T1"), true, "the one-column thread jump did not stand");
  assert.deepStrictEqual(oneNav.calls.filter((call) => Array.isArray(call) && call[0] === "oneColumn"), [["oneColumn", "thread"]],
    "the one-column thread jump did not open the thread view");
  assert.ok(oneNav.nav.backLevels().includes("jump"), "the one-column thread jump took no jump level");
});

/** A row stand-in the spot can name and `putBackOnSpot` can find again (`data-context-id`). */
const rowNamed = (id) => ({ getAttribute: (name) => (name === "data-context-id" ? id : null), className: "" });
const settle = async () => { for (let i = 0; i < 30; i += 1) await Promise.resolve(); };
const restores = (calls) => calls.filter((call) => Array.isArray(call) && call[0] === "restore").map((call) => call[1]);

test("`#2270 vibe-talk-linked-bubble-follows-back`: Back puts the Linked mark back as the spot had it, before the row, and keeps a reader's put-out", async () => {
  const marking = (mark) => {
    const state = freshState();
    state.selection = { view: "flat", threadId: null, origin: null };
    state.landSeek = true;
    state.row = { className: "" };
    state.markModel = true;
    state.mark = mark;
    const eye = rowNamed("m1");
    state.capture = { pinned: false, anchor: eye, top: 120 };
    state.listRows = [eye];
    return { state, eye, ...makeNavigation(state) };
  };
  const marksAndRestores = (calls) => calls.filter((call) => Array.isArray(call) && ["mark", "markOut", "restore"].includes(call[0]))
    .map((call) => (call[0] === "restore" ? ["restore", call[1].top] : call));

  // The issue's walk: m1 came with the mark (a first citation); a second citation lands m42 with it.
  let { state, nav, calls } = marking({ channel: "C1", id: "m1" });
  await nav.jumpToMessageInPlace({ service: "discord", channel: "C1", message: "m42", thread: "T1" });
  assert.deepStrictEqual(state.mark, { channel: "C1", id: "m42" }, "fixture: the jump did not move the mark");
  calls.length = 0;
  nav.returnFromLinkJump();
  await settle();
  assert.deepStrictEqual(marksAndRestores(calls), [["mark", "C1", "m1"], ["restore", 120]],
    "Back did not put the mark back on the row it returned to, before putting the row back");
  assert.deepStrictEqual(state.mark, { channel: "C1", id: "m1" }, "the mark stayed on the jump's target");

  // A mark the reader had put out before the jump does not come back: Back puts the target's out.
  ({ state, nav, calls } = marking(null));
  await nav.jumpToMessageInPlace({ service: "discord", channel: "C1", message: "m42", thread: "T1" });
  assert.deepStrictEqual(state.mark, { channel: "C1", id: "m42" });
  calls.length = 0;
  nav.returnFromLinkJump();
  await settle();
  assert.deepStrictEqual(marksAndRestores(calls), [["markOut"], ["restore", 120]], "Back brought back a mark the reader had put out");
  assert.equal(state.mark, null);

  // The reader put the jump's own mark out (its x, Esc) before Back: no older mark comes back over it (`#890`).
  ({ state, nav, calls } = marking({ channel: "C1", id: "m1" }));
  await nav.jumpToMessageInPlace({ service: "discord", channel: "C1", message: "m42", thread: "T1" });
  state.mark = null;
  calls.length = 0;
  nav.returnFromLinkJump();
  await settle();
  assert.deepStrictEqual(marksAndRestores(calls), [["restore", 120]], "Back brought a mark back over the reader's put-out");
  assert.equal(state.mark, null);

  // Unwired (a host without the mark's owner): Back still returns, and nothing throws.
  const bare = freshState();
  bare.selection = { view: "flat", threadId: null, origin: null };
  bare.landSeek = true;
  bare.row = { className: "" };
  bare.capture = { pinned: false, anchor: rowNamed("m1"), top: 120 };
  bare.listRows = [bare.capture.anchor];
  const plain = makeNavigation(bare);
  await plain.nav.jumpToMessageInPlace({ service: "discord", channel: "C1", message: "m42", thread: "T1" });
  plain.nav.returnFromLinkJump();
  await settle();
  assert.ok(restores(plain.calls).length === 1, "unwired, Back no longer returned");
});

test("`#2273 vibe-talk-cross-view-back-lands-wrong`: a held :email: short ref is a jump of its own, so Back undoes it, not an earlier jump", async () => {
  const state = freshState();
  state.selection = { view: "flat", threadId: null, origin: null };
  state.landSeek = true;
  state.row = { className: "" };
  const earlier = rowNamed("m10");
  const eye = rowNamed("m30");
  state.listRows = [earlier, eye];
  const { nav, calls } = makeNavigation(state);
  // An unrelated earlier jump, taken from m10 and never gone back from.
  state.capture = { pinned: false, anchor: earlier, top: 300 };
  await nav.jumpToMessageInPlace({ service: "discord", channel: "C1", message: "m20", thread: null });
  assert.deepStrictEqual(nav.backLevels(), ["jump"]);
  // The reader moves on to m30, whose `:email:` reference names m44, already drawn.
  state.capture = { pinned: false, anchor: eye, top: 120 };
  nav.onMessageLinkTap({ service: "discord", channel: "C1", message: "m44", thread: null }, null, "email");
  await settle();
  assert.deepStrictEqual(calls.filter((call) => Array.isArray(call) && call[0] === "seek").map((call) => call[1]),
    ["m20", "m44"], "the held message was not landed where it is");
  assert.deepStrictEqual(nav.backLevels(), ["jump", "jump"], "the held short ref took no Back level of its own");
  calls.length = 0;
  nav.returnFromLinkJump();
  await settle();
  assert.deepStrictEqual(restores(calls).map((place) => [place.anchor, place.top]), [[eye, 120]],
    "Back did not put the reader back on the row they tapped the short ref on");
  assert.deepStrictEqual(nav.backLevels(), ["jump"], "Back undid more than the short ref's jump");
  // The earlier jump is still there for the next Back.
  calls.length = 0;
  nav.returnFromLinkJump();
  await settle();
  assert.deepStrictEqual(restores(calls).map((place) => [place.anchor, place.top]), [[earlier, 300]]);
});

test("`#2273`: the keyboard Back (Ctrl/Cmd+[) undoes a link jump on top, as the browser's Back does", async () => {
  const state = freshState();
  state.selection = { view: "thread", threadId: "T1", origin: "flat" };
  state.landSeek = true;
  state.row = { className: "" };
  const eye = rowNamed("m30");
  state.listRows = [eye];
  state.capture = { pinned: false, anchor: eye, top: 120 };
  const { nav, calls } = makeNavigation(state);
  nav.notePlace();
  // From the thread, a link to a main message lands it in All: another place, noted as visited.
  await nav.jumpToMessageInView({ service: "discord", channel: "C1", message: "m44", thread: null }, "flat");
  state.selection = { view: "flat", threadId: null, origin: null };
  nav.notePlace();
  calls.length = 0;
  assert.equal(nav.placeFromKeyboard(-1), true);
  await settle();
  assert.deepStrictEqual(restores(calls).map((place) => [place.anchor, place.top]), [[eye, 120]],
    "Ctrl+[ walked back a visited place instead of undoing the jump");
  assert.ok(!nav.backLevels().includes("jump"), "the jump was left standing after Ctrl+[");
});

test("`#2273`: a link tapped in a message comes back to the row holding it, at its height, not to the eye's anchor", async () => {
  const state = freshState();
  state.selection = { view: "flat", threadId: null, origin: null };
  state.landSeek = true;
  state.row = { className: "" };
  const eye = rowNamed("m10");
  const tapped = { ...rowNamed("m30"), getBoundingClientRect: () => ({ top: 200 }) };
  const link = { getAttribute: () => null, getBoundingClientRect: () => ({ top: 210 }), parentElement: tapped };
  state.listRows = [eye, tapped];
  state.capture = { pinned: false, anchor: eye, top: 120 };
  const { nav, calls } = makeNavigation(state);
  nav.onMessageLinkTap({ service: "discord", channel: "C1", message: "m44", thread: null }, null, null, link);
  await settle();
  calls.length = 0;
  nav.returnFromLinkJump();
  await settle();
  assert.deepStrictEqual(restores(calls).map((place) => [place.anchor, place.top]), [[tapped, 200]],
    "Back did not put back the row the link was tapped in");
});

test("`#2147 vibe-talk-linked-jump-centers-target`: every linked-message jump lands centred", async () => {
  for (const take of ["link", "inPlace", "inView"]) {
    const state = freshState();
    state.selection = { view: "flat", threadId: null, origin: null };
    state.landSeek = true;
    state.row = { className: "" };
    const { nav } = makeNavigation(state);
    const ref = { service: "discord", channel: "C1", message: "m42", thread: null };
    if (take === "link") await nav.jumpToMessageLink(ref);
    else if (take === "inPlace") await nav.jumpToMessageInPlace(ref);
    else await nav.jumpToMessageInView(ref, "flat");
    assert.deepStrictEqual(state.reveals, [true], `a ${take} jump did not ask for a centred landing`);
  }
  // An opened-by deep link lands centred too (its seek calls `landOnDeepLink`).
  const state = freshState();
  state.landSeek = true;
  state.row = { className: "" };
  const { nav } = makeNavigation(state);
  assert.equal(nav.landOnDeepLink("m42"), true, "the deep-link landing found no row");
  assert.deepStrictEqual(state.reveals, [true], "a deep-link landing was not centred");
});

test("`#2080`: a plain jump to a thread reply still drills into its thread (`#543` kept)", async () => {
  const state = freshState();
  state.selection = { view: "flat", threadId: null, origin: null };
  state.landSeek = true;
  state.row = { className: "" };
  const { nav, calls } = makeNavigation(state);
  await nav.jumpToMessageLink({ service: "discord", channel: "C1", message: "m42", thread: "T1" });
  assert.deepStrictEqual(calls.filter((call) => Array.isArray(call) && call[0] === "oneColumn"), [["oneColumn", "thread"]],
    "an ordinary message link no longer opens its thread");
});

test("`#2080`: a jump that lands nothing says why, persistently (not-found)", async () => {
  const state = freshState();
  state.selection = { view: "flat", threadId: null, origin: null };
  state.landSeek = false;
  state.row = null;
  state.older = { moreAbove: false, cursor: null };
  const { nav, calls } = makeNavigation(state);
  await nav.jumpToMessageInPlace({ service: "discord", channel: "C1", message: "m404", thread: null });
  assert.ok(calls.some((call) => Array.isArray(call) && call[0] === "error" &&
    call[1] === "That message couldn't be found in this channel."),
    "a failed jump was a silent no-op");
});

test("`#2080`: a jump short of loaded history offers Load older as its next step", async () => {
  const state = freshState();
  state.selection = { view: "flat", threadId: null, origin: null };
  state.landSeek = false;
  state.row = null;
  state.older = { moreAbove: true, cursor: "c" };
  const { nav, calls } = makeNavigation(state);
  await nav.jumpToMessageInPlace({ service: "discord", channel: "C1", message: "m404", thread: null });
  assert.ok(calls.some((call) => Array.isArray(call) && call[0] === "error" &&
    call[1] === "That message is further back than what's loaded."),
    "a further-back jump did not name its reason");
});

test("`#3359 shell navigation`: a linked row answers only its own column's Escape, covered cards don't take it, and cards beside Transcripts do", () => {
  const state = freshState();
  state.transcripts = true;
  state.sideCards = true;
  const { nav, elements } = makeNavigation(state);
  // The factory asks for these by id, so the test holds the same elements it does.
  nav.linkedRowShown({ parentNode: null });
  const cards = elements.get("side-cards");
  assert.ok(cards, "fixture: the navigation never asked for the cards");
  elements.set("side-scroll", { getBoundingClientRect: () => ({ top: 0, bottom: 600 }) });
  const card = { parentNode: cards, getBoundingClientRect: () => ({ top: 40, bottom: 120 }) };
  // Two columns: no thread list is laid out and the cards don't cycle, and the cards
  // are the reader's all the same — but only from their own column, since Escape in
  // the day beside them has the index to go back to.
  state.layout = "two";
  state.sideInSight = true;
  state.column = "side";
  assert.equal(nav.linkedRowShown(card), true, "a linked card beside Transcripts wasn't in sight");
  state.column = "main";
  assert.equal(nav.linkedRowShown(card), false, "a linked card beside a day swallowed the day's Escape");
  // The list layout covered whole: the same box measures, and nobody can see it.
  state.layout = "list";
  state.sideInSight = false;
  state.column = "side";
  assert.equal(nav.linkedRowShown(card), false, "a linked card behind Transcripts took Escape");
  // A plain row is its column's list, and no other: under Transcripts it answers
  // nobody, in sight it answers the left column, and the right thread's Escape
  // doesn't reach back into it.
  state.layout = "one";
  state.visibleList = { children: [] };
  const row = { parentNode: state.visibleList };
  state.column = "main";
  assert.equal(nav.linkedRowShown(row), false, "a linked row under Transcripts took Escape");
  state.transcripts = false;
  assert.equal(nav.linkedRowShown(row), true, "the linked row wasn't in sight once the view went");
  state.layout = "two";
  state.column = "side";
  state.visibleList = { children: [] };
  assert.equal(nav.linkedRowShown(row), false, "the right column's Escape put out the left column's mark");
});

test("`#3359 vibe-talk-mode-popup`: an arrival holds a waiting reply before its preliminary way back, and asks once its place stands", () => {
  // Back or Forward from the list first goes to whatever Escape would
  // show, and that preliminary layout is settled enough to dock a
  // waiting reply where clearing Pinned redraws Main in sight. The
  // page test drives the composition for real, remembered thread and
  // all; here the order itself is held, for a thread, for columns with
  // a side thread still to come, and for an arrival that lands exactly
  // where its preliminary step put it, which mustn't strand the reply
  // unready. No "keep" travels with any step: the session's count is
  // what keeps a nested destination from asking.
  const ask = "askReply";
  const place = (over) => ({ screen: "main", channel: "C1", layout: "one", view: null,
    thread: null, origin: null, side: null, ...over });
  const fromList = () => {
    const state = freshState();
    state.layout = "list";
    state.onListBack = () => { state.layout = "one"; state.selection = { view: "flat", threadId: null, origin: null }; };
    return { state, ...makeNavigation(state) };
  };

  {
    const { nav, calls } = fromList();
    nav.showChannelPlace(place({ view: "thread", thread: "T1", origin: "main" }));
    assert.deepStrictEqual(calls, ["holdReply", "listBack", ["oneColumn", "thread"], ask],
      "a thread arrival asked in the layout it was only passing through");
  }
  {
    const { state, nav, calls } = fromList();
    state.onChooseView = () => { state.layout = "two"; };
    nav.showChannelPlace(place({ layout: "two", side: "T1" }));
    assert.deepStrictEqual(calls, ["holdReply", "listBack",
      ["chooseView", "columns"], ["sideThread", "T1"], ask],
      "columns asked before their side thread stood");
  }
  {
    // The preliminary step was the destination: the early return still asks.
    const { nav, calls } = fromList();
    nav.showChannelPlace(place({ view: "flat" }));
    assert.deepStrictEqual(calls, ["holdReply", "listBack", ask],
      "an arrival landing on its preliminary step stranded the reply unready");
  }
  {
    // A thread from the list itself is the shared destination, held
    // through the preliminary return all the same.
    const { nav, calls } = fromList();
    nav.showChannelPlace(place({ view: "thread", thread: "T1", origin: "list" }));
    assert.deepStrictEqual(calls, ["holdReply", "listBack", ["threadFromList", "T1"], ask]);
  }
});

test("`#3469 system-messages-page`: an arrival whose preliminary step lost the credential chooses no view and no side thread", async () => {
  // Navigation held no capture at all here. Back and Forward call
  // `leaveThread` or `threadListBack`, which read and can forget, and
  // then chose a view or selected a side thread for the old place —
  // each of those capturing afresh, which after a forget validates
  // the replacement. The reply ask still appears in every case,
  // because the hold's `finally` runs either way and the forget left
  // it nothing to dock.
  const ask = "askReply";
  const place = (over) => ({ screen: "main", channel: "C1", layout: "one", view: null,
    thread: null, origin: null, side: null, ...over });
  const fromList = () => {
    const state = freshState();
    let token = "old";
    state.captureCredential = () => { const held = token; return () => token === held; };
    state.layout = "list";
    state.onListBack = () => {
      state.layout = "one";
      state.selection = { view: "flat", threadId: null, origin: null };
    };
    return { state, flip: () => { token = "new"; }, ...makeNavigation(state) };
  };

  {
    // The preliminary step itself forgets, on the way to columns.
    const { state, flip, nav, calls } = fromList();
    const back = state.onListBack;
    state.onListBack = () => { back(); flip(); };
    state.onChooseView = () => { state.layout = "two"; };
    nav.showChannelPlace(place({ layout: "two", side: "T1" }));
    assert.deepStrictEqual(calls, ["holdReply", "listBack", ask],
      "an arrival chose columns or a side thread for the old place under the replacement");
  }
  {
    // Laying the columns out reads too, so the side thread behind it
    // gets its own ask rather than riding the preliminary one.
    const { state, flip, nav, calls } = fromList();
    state.onChooseView = () => { state.layout = "two"; flip(); };
    nav.showChannelPlace(place({ layout: "two", side: "T1" }));
    assert.deepStrictEqual(calls, ["holdReply", "listBack", ["chooseView", "columns"], ask],
      "the side thread was selected behind columns that had lost the credential");
  }
  {
    // The control: without a flip the same arrival still goes whole,
    // so the two cases above aren't passing on a fixture that never
    // chose anything.
    const { state, nav, calls } = fromList();
    state.onChooseView = () => { state.layout = "two"; };
    nav.showChannelPlace(place({ layout: "two", side: "T1" }));
    assert.deepStrictEqual(calls, ["holdReply", "listBack",
      ["chooseView", "columns"], ["sideThread", "T1"], ask]);
  }

  // The jump highlight from the same bullet. `jumpFromSpot` holds its
  // own capture, so a jump that lost its credential stopped there,
  // but `highlightThreadRoot` behind it took a fresh one by default
  // and could mark whatever row recovery put first. Staged from
  // Documents, which is the path that highlights: the entry read is
  // where the credential goes.
  const jump = async (flips) => {
    const state = freshState();
    let token = "old";
    state.captureCredential = () => { const held = token; return () => token === held; };
    state.view = "docs";
    state.markModel = true;
    const row = { getAttribute: (name) => (name === "data-id" || name === "data-context-id" ? "T1" : null) };
    state.visibleList = { children: [row] };
    if (flips) state.onLoad = () => { token = "new"; };
    const { nav, calls } = makeNavigation(state);
    await nav.jumpToGotoRef("thread", { service: "discord", channel: "C1", message: null, thread: "T1" });
    return { state, calls };
  };
  const whole = await jump(false);
  assert.ok(whole.calls.some((call) => Array.isArray(call) && call[0] === "mark"),
    "fixture: an ordinary jump from Documents didn't highlight the thread root");
  const lost = await jump(true);
  assert.ok(!lost.calls.some((call) => Array.isArray(call) && call[0] === "mark"),
    "a jump that lost its credential marked a row under the replacement");
  assert.deepStrictEqual(lost.state.reveals ?? [], [],
    "a jump that lost its credential revealed a row under the replacement");
});

test("`#3469`: the entry read doesn't re-arm the poll behind a side read that lost its credential", async () => {
  const lost = freshState();
  lost.sideAnswer = false;
  const first = makeNavigation(lost);
  await first.nav.readEnteredChannel(false);
  assert.ok(!first.calls.includes("schedulePoll"),
    "the entry read re-armed the timer the side read's forget had stopped");

  // Its own capture beside the booleans: a swap in the gap behind the
  // side read's last check is the `finally`'s to notice.
  const swapped = freshState();
  let token = "old";
  swapped.captureCredential = () => { const held = token; return () => token === held; };
  const second = makeNavigation(swapped);
  const readSide = second.calls;
  swapped.sideAnswer = true;
  const entering = second.nav.readEnteredChannel(false);
  token = "new";
  await entering;
  assert.ok(!readSide.includes("schedulePoll"), "an unnoticed swap still re-armed the poll");

  const whole = makeNavigation(freshState());
  await whole.nav.readEnteredChannel(false);
  assert.ok(whole.calls.includes("schedulePoll"), "an ordinary entry didn't arm the poll");
});

test("`#3469 system-messages-page`: Back to Settings reads nothing under a replacement the arrival noticed", () => {
  // The arrival captured and asked on its own, but its refusal didn't
  // stop the screen behind it. No preliminary step is needed: swap
  // the token in another tab, press Back to a Settings place, and the
  // arrival's capture ran the whole forget before `showPlace` showed
  // Settings anyway, where five refreshes captured fresh and found
  // the replacement simply standing there.
  const under = { screen: "main", channel: "C1", layout: "one", view: "main",
    thread: null, origin: null, side: null };
  const setup = () => {
    const state = freshState();
    let token = "old";
    let seen = "old";
    // The real session as far as noticing goes: a capture that finds
    // storage changed answers nothing, and only the next one sees the
    // replacement standing.
    state.captureCredential = () => {
      if (token !== seen) { seen = token; return () => false; }
      const held = token;
      return () => token === held;
    };
    return { state, flip: () => { token = "new"; }, ...makeNavigation(state) };
  };
  const shown = (calls) => calls.filter((call) => Array.isArray(call) && call[0] === "showScreen");

  {
    const { flip, nav, calls } = setup();
    flip();
    nav.showPlace({ screen: "settings", channel: "C1", under, from: null, entry: null });
    assert.deepStrictEqual(shown(calls), [],
      "Settings showed, and refreshed its routes, under a replacement the arrival had noticed");
  }
  {
    // The preliminary step forgets instead, which is the case the
    // arrival's own ask already handled for the channel alone.
    const { state, flip, nav, calls } = setup();
    state.layout = "list";
    state.onListBack = () => { state.layout = "one"; flip(); };
    nav.showPlace({ screen: "settings", channel: "C1", under, from: null, entry: null });
    assert.ok(calls.includes("listBack"), "fixture: the preliminary step didn't run");
    assert.deepStrictEqual(shown(calls), [],
      "Settings showed behind a preliminary step that lost the credential");
  }
  {
    // Help reached from Settings takes the same door, and showing
    // Settings on the way reads too, so Help gets its own ask.
    const { state, flip, nav, calls } = setup();
    state.onShowScreen = () => flip();
    nav.showPlace({ screen: "help", channel: "C1", under, from: "settings", entry: null });
    assert.ok(!calls.some((call) => Array.isArray(call) && call[0] === "showHelp"),
      "Help showed behind a Settings screen that had lost the credential");
  }
  {
    // The controls, so none of the above passes on a fixture that
    // never showed anything.
    const { nav, calls } = setup();
    nav.showPlace({ screen: "settings", channel: "C1", under, from: null, entry: null });
    assert.deepStrictEqual(shown(calls), [["showScreen", "settings"]]);
    const help = setup();
    help.nav.showPlace({ screen: "help", channel: "C1", under, from: "settings", entry: "keys" });
    assert.ok(help.calls.some((call) => Array.isArray(call) && call[0] === "showHelp"),
      "an ordinary arrival at Help from Settings didn't show it");
  }
});

/**
 * The real navigation, screens, screen showing, screen keys and
 * credential session together (`#3469`), because the defects here
 * lived between them: a fake capture that always had a token couldn't
 * reach signed-out navigation, and a fake screen with no refreshes
 * couldn't reach a swap inside Settings. The refresh stubs do what
 * the real boxes do at entry — capture fresh, stand down where that
 * capture doesn't stand, otherwise record a read under the token
 * storage then held — and a hook can swap the token before a helper
 * captures or behind the read it started.
 */
function realScreens({ token = "old", refused = false } = {}) {
  globalThis.document ??= { activeElement: null };
  const state = freshState();
  state.token = token;
  const hooks = {};
  const reads = [];
  const forgets = [];
  const screens = SHELL.createScreens();
  state.screenOwner = screens;
  const session = API.createCredentialSession(() => state.token, (why) => {
    forgets.push(why);
    // The forget's tail in the entry: a replacement with no token
    // left puts the page on sign-in, a tokened one schedules recovery.
    if (why === "replaced" && !state.token) screens.arrive("signin", screens.screen());
  });
  if (refused) {
    session.refuse(session.capture(), 401, "unauthenticated");
    forgets.length = 0;
  }
  const captureCredential = () => {
    const capture = session.capture();
    return () => capture !== null && session.stands(capture);
  };
  state.captureCredential = captureCredential;
  state.captureCredentialAct = () => session.captureAct();
  const refresh = (name) => () => {
    hooks[`${name}Before`]?.();
    if (captureCredential()()) reads.push(`${name}@${state.token}`);
    hooks[name]?.();
  };
  const elements = new Map();
  const el = (id) => {
    if (!elements.has(id)) {
      elements.set(id, { id, hidden: true, textContent: "", attrs: {},
        setAttribute(name, value) { this.attrs[name] = value; },
        getAttribute(name) { return this.attrs[name] ?? null; } });
    }
    return elements.get(id);
  };
  const showing = SHELL.createScreenShowing(new Proxy({
    screens, el, browserReading: () => false, focusLost: () => false,
    renderControlBar: () => hooks.controlBar?.(),
    pointSettingsAtReading: () => hooks.point?.(),
    refreshUpstreamClear: refresh("upstream"), refreshChannelHistory: refresh("history"),
    refreshAgentPrefix: refresh("prefix"), refreshLabels: refresh("labels"),
    renderDismissedSends: () => hooks.dismissed?.(),
    captureCredentialAct: () => session.captureAct(),
  }, { get: (held, name) => (name in held ? held[name] : () => {}) }));
  const keys = SHELL.createScreenKeys(new Proxy({
    screens,
    showScreen: (name, stands) => showing.showScreen(name, stands),
    closeSettings: () => showing.closeSettings(),
    showHelp: () => showing.showScreen("help"),
    byId: el, openMenus: () => [],
  }, { get: (held, name) => (name in held ? held[name] : () => false) }));
  state.showScreen = (name, stands) => showing.showScreen(name, stands);
  state.closeHelp = (stands) => keys.closeHelp(stands);
  state.closeSettings = () => showing.closeSettings();
  state.showHelp = () => showing.showScreen("help");
  const made = makeNavigation(state);
  return { state, hooks, reads, forgets, screens, session, showing, keys, refresh, ...made };
}

test("`#3469 system-messages-page`: Back and Forward work with no credential, and the places survive", () => {
  // A request capture answers null for a noticed replacement, no
  // token and a refused token alike, and the first guard treated all
  // three as "don't go". It was worse than a dead key: `visits.walk`
  // moves the index before the act runs, so `notePlace` behind a
  // refused press overwrote the Settings place with the Help place
  // the reader never left, and Forward had nothing to recover. This
  // is at the keyboard for that reason.
  for (const [label, made, channel] of [
    ["signed out", realScreens({ token: "" }), ""],
    ["refused", realScreens({ refused: true }), "C1"],
  ]) {
    const { state, screens, showing, nav, reads, forgets } = made;
    state.channel = channel;
    if (channel) showing.showScreen("main");
    showing.showScreen("settings");
    nav.notePlace();
    screens.setHelpReturn("settings");
    showing.showScreen("help");
    nav.notePlace();
    assert.deepStrictEqual(nav.visits.position(), { at: 1, length: 2 }, `${label}: fixture places`);
    assert.equal(nav.placeFromKeyboard(-1), true);
    assert.equal(screens.screen(), "settings", `${label}: Ctrl/Cmd+[ didn't show Settings`);
    assert.deepStrictEqual(nav.visits.position(), { at: 0, length: 2 }, `${label}: the index`);
    assert.equal(nav.placeFromKeyboard(1), true);
    assert.equal(screens.screen(), "help", `${label}: Ctrl/Cmd+] didn't show Help again`);
    // And once more, which is what an overwritten Settings place
    // couldn't do: the place at the first index is still Settings.
    assert.equal(nav.placeFromKeyboard(-1), true);
    assert.deepStrictEqual([screens.screen(), nav.visits.position()],
      ["settings", { at: 0, length: 2 }], `${label}: the Settings place was overwritten`);
    assert.deepStrictEqual(reads, [], `${label}: a refresh didn't stand down on its own capture`);
    assert.deepStrictEqual(forgets, [], `${label}: ordinary navigation spent a clear`);
  }

  // The control with a token standing, so the cases above aren't
  // passing on a fixture whose refreshes never read.
  const whole = realScreens();
  whole.showing.showScreen("main");
  whole.showing.showScreen("settings");
  whole.nav.notePlace();
  whole.screens.setHelpReturn("settings");
  whole.showing.showScreen("help");
  whole.nav.notePlace();
  whole.reads.length = 0;
  assert.equal(whole.nav.placeFromKeyboard(-1), true);
  assert.equal(whole.screens.screen(), "settings");
  assert.deepStrictEqual(whole.reads,
    ["upstream@old", "history@old", "prefix@old", "labels@old"],
    "an ordinary Back to Settings didn't refresh once, inside Help's close");
  assert.equal(whole.nav.placeFromKeyboard(1), true);
  assert.equal(whole.screens.screen(), "help");
});

test("`#3469 system-messages-page`: a swap inside Settings ends its sequence where it ran", () => {
  // The screen had no ask between its refreshes, so a swap during
  // its DOM work had the first helper notice it and stand down while
  // every helper behind that one captured fresh and read under the
  // replacement. Each case swaps at a different joint and the reads
  // are the whole assertion.
  const opening = (swapAt, options) => {
    const made = realScreens(options);
    made.showing.showScreen("main");
    if (swapAt) made.hooks[swapAt] = () => { made.state.token = "new"; };
    // The gear as the entry wires it: its labels refresh stands
    // behind the opening only where the opening stood.
    const stood = made.showing.showScreen("settings");
    if (stood) made.refresh("labels")();
    return { ...made, stood };
  };
  for (const [label, swapAt, wanted] of [
    ["the control bar", "controlBar", []],
    ["pointing at the reading channel", "point", []],
    ["upstream-clear, behind its read", "upstream", ["upstream@old"]],
    ["history, before it captures", "historyBefore", ["upstream@old"]],
    ["the agent prefix, behind its read", "prefix", ["upstream@old", "history@old", "prefix@old"]],
    ["labels, before it captures", "labelsBefore", ["upstream@old", "history@old", "prefix@old"]],
  ]) {
    const { reads, forgets, stood } = opening(swapAt);
    assert.deepStrictEqual(reads, wanted, `a swap in ${label} read under the replacement`);
    assert.deepStrictEqual(forgets, ["replaced"], `a swap in ${label} wasn't forgotten once`);
    assert.equal(stood, false, `the opening answered stood behind a swap in ${label}`);
  }
  // A token arriving where none stood is a state that moved too,
  // which only the remembered generation can tell from ordinary
  // signed-out navigation.
  const arrived = opening("controlBar", { token: "" });
  assert.deepStrictEqual([arrived.reads, arrived.forgets, arrived.stood], [[], ["replaced"], false],
    "a token another tab saved mid-opening was read under");
  // A swap already standing when the gear is pressed: the opening
  // notices it, the forget runs, and the screen doesn't open at all.
  const before = realScreens();
  before.showing.showScreen("main");
  before.state.token = "new";
  assert.equal(before.showing.showScreen("settings"), false);
  assert.deepStrictEqual([before.screens.screen(), before.reads, before.forgets],
    ["main", [], ["replaced"]], "Settings opened under a replacement its capture noticed");
  // The control.
  const whole = opening(null);
  assert.deepStrictEqual(whole.reads,
    ["upstream@old", "history@old", "prefix@old", "labels@old", "labels@old"],
    "an ordinary gear press didn't refresh Settings and its labels");
  assert.equal(whole.stood, true);

  // Help's own Back captures for itself, and Back hands the same
  // close the act's capture; a swap in the control bar either way
  // reads nothing behind it.
  for (const label of ["Help's Back", "the chord"]) {
    const made = realScreens();
    made.showing.showScreen("main");
    made.showing.showScreen("settings");
    made.nav.notePlace();
    made.screens.setHelpReturn("settings");
    made.showing.showScreen("help");
    made.nav.notePlace();
    made.reads.length = 0;
    made.hooks.controlBar = () => { made.state.token = "new"; };
    if (label === "the chord") made.nav.placeFromKeyboard(-1);
    else made.keys.closeHelp();
    assert.deepStrictEqual(made.reads, [], `${label} read under a replacement the screen noticed`);
    assert.deepStrictEqual(made.forgets, ["replaced"], `${label} didn't forget once`);
  }
  // Help reached from a Settings place: the screen on the way loses
  // the credential, and Help doesn't show behind it.
  const help = realScreens();
  help.showing.showScreen("main");
  help.hooks.controlBar = () => { help.state.token = "new"; };
  const under = { screen: "main", channel: "C1", layout: "one", view: "main",
    thread: null, origin: null, side: null };
  help.nav.showPlace({ screen: "help", channel: "C1", under, from: "settings", entry: null });
  assert.deepStrictEqual(help.reads, [], "the Settings on the way to Help read under the replacement");
  assert.notEqual(help.screens.screen(), "help", "Help showed behind a Settings that lost the credential");
});
