// How old what is on screen is, said over the list: its owner, over fakes
// (`#624 voice-page-modularity`).

import assert from "node:assert/strict";
import { test } from "node:test";
import { createFreshness, FRESHNESS_RATE_NOTICE_MS } from "../../../web/src/view/channel/freshness.ts";

test("setting freshness draws the pill with the live words", () => {
  const state = { freshness: "fresh", freshAt: 42, refreshing: false };
  const pill = { textContent: "", hidden: true, attrs: {}, setAttribute(k, v) { this.attrs[k] = v; }, getAttribute(k) { return this.attrs[k]; }, removeAttribute(k) { delete this.attrs[k]; } };
  const gesture = { hidden: true, getAttribute: () => null };
  const timers = new Map();
  let nextTimer = 1;
  const clock = {
    setTimeout: (fn, ms) => { const id = nextTimer++; timers.set(id, { fn, ms }); return id; },
    clearTimeout: (id) => { timers.delete(id); },
  };
  const owner = createFreshness({
    clock,
    now: () => 1000000,
    loadState: () => state,
    side: () => false,
    el: (id) => (id === "channel-freshness" ? pill : gesture),
    leftEl: () => pill,
    stamp: (at) => `at ${at}`,
    liveAttached: () => true,
    liveDelivery: () => "stream",
    staleWords: () => "",
    chatServiceOf: () => "the chat service",
    selectedChannelId: () => "c1",
    view: () => "discord",
    searchOpen: () => false,
    columnsShown: () => false,
    sideColumn: () => ({ mode: "closed" }),
    mainColumn: () => null,
    inColumn: (_column, act) => act(),
    sideColumnUp: () => false,
    threadListFailure: () => "",
    threadListLandedAt: () => 0,
    setTextIfChanged: (node, text) => { node.textContent = text; },
    holdingReader: (act) => act(),
    keepingCardPlace: (act) => act(),
  });
  owner.setChannelFreshness("fresh");
  assert.equal(state.freshness, "fresh");
  assert.equal(pill.textContent, "Live · updated at 42");
  assert.equal(pill.attrs["data-state"], "fresh");
  assert.equal(pill.hidden, false);
  // `#1862`: a current pill is marked to wait, never floated over the first card.
  assert.equal(pill.attrs["data-idle"], "", "the current pill was not marked to wait");
  // `#1837`: a current pill takes itself away on its clock (state, not sleep).
  const armed = [...timers.values()];
  assert.equal(armed.length, 1, "no auto-away timer was armed for a current pill");
  armed[0].fn();
  assert.equal(pill.hidden, true, "the current pill stayed after its clock");
});

test("`#2582 freshness-pill-blames-provider`: the pill keeps a decision's stale reason, and a bare state clears it", () => {
  const state = { freshness: "fresh", freshAt: 42, refreshing: false, staleReason: null };
  const pill = { textContent: "", hidden: true, attrs: {}, setAttribute(k, v) { this.attrs[k] = v; }, getAttribute(k) { return this.attrs[k]; }, removeAttribute(k) { delete this.attrs[k]; } };
  const gesture = { hidden: true, getAttribute: () => null };
  const seen = [];
  const owner = createFreshness({
    clock: { setTimeout: () => 1, clearTimeout: () => {} },
    now: () => 1000000,
    loadState: () => state,
    side: () => false,
    el: (id) => (id === "channel-freshness" ? pill : gesture),
    leftEl: () => pill,
    stamp: (at) => `at ${at}`,
    liveAttached: () => false,
    liveDelivery: () => "off",
    staleWords: (stateArg, at, refreshing, what, service, reason) => { seen.push([stateArg, reason]); return `words:${stateArg}:${reason}`; },
    chatServiceOf: () => "Slack",
    selectedChannelId: () => "c1",
    view: () => "discord",
    searchOpen: () => false,
    columnsShown: () => false,
    sideColumn: () => ({ mode: "closed" }),
    mainColumn: () => null,
    inColumn: (_column, act) => act(),
    sideColumnUp: () => false,
    threadListFailure: () => "",
    threadListLandedAt: () => 0,
    setTextIfChanged: (node, text) => { node.textContent = text; },
    holdingReader: (act) => act(),
    keepingCardPlace: (act) => act(),
  });
  owner.setChannelFreshness("stale", "not_scheduled");
  assert.equal(state.staleReason, "not_scheduled");
  assert.equal(pill.textContent, "words:stale:not_scheduled");
  // A state set without a reason (a read failure's, say) must not borrow the old reason.
  owner.setChannelFreshness("slow");
  assert.equal(state.staleReason, null);
  assert.deepEqual(seen[seen.length - 1], ["slow", null]);
});

// `#3331 vibe-refresh-one-cause`: the page notice and its lifecycle, over two
// columns that switch the way `inColumn` does (each with its own load state).
function rateHarness() {
  const mk = () => ({ textContent: "", hidden: true, attrs: {}, setAttribute(k, v) { this.attrs[k] = v; }, getAttribute(k) { return this.attrs[k]; }, removeAttribute(k) { delete this.attrs[k]; } });
  const pill = mk(), side = mk(), gesture = { hidden: true, getAttribute: () => null }, dismiss = mk();
  const main = { name: "main", state: { freshness: "fresh", freshAt: 0, refreshing: false, staleReason: null } };
  const right = { name: "side", mode: "thread", state: { freshness: "fresh", freshAt: 0, refreshing: false, staleReason: null } };
  const timers = new Map();
  let nextTimer = 1;
  const h = {
    pill, side, main, right, timers,
    active: main, now: 1000000, provider: "Slack", columns: true, sideUp: true,
    threadFailure: "", threadLandedAt: 0,
    inColumn(column, act) { const was = h.active; h.active = column; try { return act(); } finally { h.active = was; } },
    fireTimers(ms) { for (const [id, t] of [...timers]) if (t.ms === ms) { timers.delete(id); t.fn(); } },
  };
  h.owner = createFreshness({
    clock: {
      setTimeout: (fn, ms) => { const id = nextTimer++; timers.set(id, { fn, ms }); return id; },
      clearTimeout: (id) => { timers.delete(id); },
    },
    now: () => h.now,
    loadState: () => h.active.state,
    side: () => h.active === right,
    el: (id) => (id === "channel-freshness" ? pill : id === "channel-freshness-dismiss" ? dismiss : gesture),
    leftEl: () => side,
    stamp: (at) => `at ${at}`,
    liveAttached: () => false,
    liveDelivery: () => "off",
    staleWords: (state, at, _r, what, _s, reason) => (state === "fresh" ? "" : `words:${what}:${state}:${reason || ""}:at ${at}`),
    chatServiceOf: () => h.provider,
    selectedChannelId: () => "c1",
    view: () => "discord",
    searchOpen: () => false,
    columnsShown: () => h.columns,
    sideColumn: () => right,
    mainColumn: () => main,
    inColumn: h.inColumn,
    sideColumnUp: () => h.sideUp,
    threadListFailure: () => h.threadFailure,
    threadListLandedAt: () => h.threadLandedAt,
    setTextIfChanged: (n, t) => { n.textContent = t; },
    holdingReader: (a) => a(),
    keepingCardPlace: (a) => a(),
  });
  return h;
}

function rateLimit(h, column, at) {
  column.state.freshAt = at;
  h.inColumn(column, () => h.owner.setChannelFreshness("failed", "provider_rate_limited"));
}

test("`#3331`: two columns on one ceiling show one notice, and the side line stays quiet", () => {
  const h = rateHarness();
  rateLimit(h, h.main, 900000);
  rateLimit(h, h.right, 800000);
  // The pill owns the cause, dated to the oldest copy either column holds.
  assert.equal(h.pill.textContent, "Slack rate-limited since at 800000 · last copy shown");
  assert.equal(h.pill.hidden, false);
  assert.equal(h.side.textContent, "");
  assert.equal(h.side.hidden, true);
  // The thread list behind the cards is the same cause, not a second failure.
  h.right.mode = "list";
  h.threadFailure = "failed";
  h.threadLandedAt = 700000;
  h.owner.renderSideFreshness();
  assert.equal(h.side.textContent, "");
  assert.equal(h.side.hidden, true);
  // The list on its own hides the pill in the stylesheet (`#281`), so there
  // the side line carries the one notice instead of hiding the cause.
  h.columns = false;
  h.owner.renderSideFreshness();
  assert.equal(h.side.textContent, h.pill.textContent);
  assert.equal(h.side.hidden, false);
});

test("`#3331`: a side column that hits the ceiling first still puts the notice on the pill", () => {
  const h = rateHarness();
  h.main.state.freshAt = 950000;
  rateLimit(h, h.right, 800000);
  assert.match(h.pill.textContent, /^Slack rate-limited since at 800000/);
  assert.equal(h.side.textContent, "");
});

test("`#3331`: a successful refresh clears the notice, and nothing borrows it afterwards", () => {
  const h = rateHarness();
  h.right.mode = "list";
  h.threadFailure = "failed";
  h.threadLandedAt = 700000;
  rateLimit(h, h.main, 900000);
  h.owner.renderSideFreshness();
  assert.equal(h.side.textContent, "", "the tied thread-list failure was not quiet");
  h.main.state.freshAt = 1000000;
  h.owner.setChannelFreshness("fresh");
  assert.equal(h.pill.textContent, "Updated at 1000000");
  h.owner.renderSideFreshness();
  assert.equal(h.side.textContent, "words:threads:failed::at 700000",
    "the thread list kept borrowing a notice a success had cleared");
});

test("`#3331`: provider, time, and offline all keep the thread list from borrowing a ceiling", () => {
  const h = rateHarness();
  h.right.mode = "list";
  h.threadFailure = "failed";
  h.threadLandedAt = 700000;
  rateLimit(h, h.main, 900000);
  h.provider = "Discord";
  h.owner.renderSideFreshness();
  assert.equal(h.side.textContent, "words:threads:failed::at 700000", "Discord borrowed Slack's ceiling");
  h.owner.renderChannelFreshness();
  assert.doesNotMatch(h.pill.textContent, /rate-limited since/, "the pill kept another provider's notice");
  // A list that landed after the ceiling was noted failed for a newer reason.
  h.provider = "Slack";
  h.threadLandedAt = h.now + 1000;
  h.owner.renderSideFreshness();
  assert.match(h.side.textContent, /^words:threads:failed/, "a failure after a landing borrowed the old ceiling");
  // Offline is a network failure, never a provider ceiling.
  h.threadLandedAt = 700000;
  h.threadFailure = "offline";
  h.owner.renderSideFreshness();
  assert.equal(h.side.textContent, "words:threads:offline::at 700000");
});

test("`#3331`: expiry ends the borrowing, and a newer cause replaces the notice", () => {
  const h = rateHarness();
  h.right.mode = "list";
  h.threadFailure = "failed";
  h.threadLandedAt = 700000;
  rateLimit(h, h.main, 900000);
  h.now += FRESHNESS_RATE_NOTICE_MS;
  h.fireTimers(FRESHNESS_RATE_NOTICE_MS);
  // The column's own stale copy still says so; the page notice no longer
  // claims the thread list's failure, whose cause is now unproved.
  assert.equal(h.pill.textContent, "words:messages:failed:provider_rate_limited:at 900000");
  assert.equal(h.side.textContent, "words:threads:failed::at 700000");
  // A newer cause in a column replaces a live notice rather than standing under it.
  h.now += 1000;
  rateLimit(h, h.main, 1100000);
  assert.match(h.pill.textContent, /^Slack rate-limited since at 1100000/);
  h.owner.setChannelFreshness("slow", "provider_timeout");
  assert.equal(h.pill.textContent, "words:messages:slow:provider_timeout:at 1100000");
  h.owner.renderSideFreshness();
  assert.match(h.side.textContent, /^words:threads:failed/);
  // Another provider's ceiling is a new notice, not a renewal of the old one.
  h.provider = "Discord";
  rateLimit(h, h.main, 1200000);
  assert.match(h.pill.textContent, /^Discord rate-limited since at 1200000/);
});

