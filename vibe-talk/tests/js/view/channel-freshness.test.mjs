// How old what is on screen is, said over the list: its owner, over fakes
// (`#624 voice-page-modularity`).

import assert from "node:assert/strict";
import { test } from "node:test";
import { createFreshness } from "../../../web/src/view/channel/freshness.ts";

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

test("one rate limit paints one dated cause across columns and the thread list", () => {
  const state = { freshness: "fresh", freshAt: 42, refreshing: false, staleReason: null };
  const mk = () => ({ textContent: "", hidden: true, attrs: {}, setAttribute(k, v) { this.attrs[k] = v; }, getAttribute(k) { return this.attrs[k]; }, removeAttribute(k) { delete this.attrs[k]; } });
  const pill = mk(), side = mk(), gesture = { hidden: true, getAttribute: () => null };
  let sideUp = false;
  const owner = createFreshness({
    clock: { setTimeout: () => 1, clearTimeout: () => {} }, loadState: () => state,
    side: () => false, el: (id) => (id === "channel-freshness" ? pill : gesture),
    leftEl: () => side, stamp: (at) => `at ${at}`, liveAttached: () => false,
    liveDelivery: () => "off", staleWords: () => "Refresh failed",
    chatServiceOf: () => "Slack", selectedChannelId: () => "c1", view: () => "discord",
    searchOpen: () => false, columnsShown: () => false, sideColumn: () => ({ mode: "closed" }),
    mainColumn: () => null, inColumn: (_c, act) => act(), sideColumnUp: () => sideUp,
    threadListFailure: () => "failed", threadListLandedAt: () => 99,
    setTextIfChanged: (n, t) => { n.textContent = t; }, holdingReader: (a) => a(), keepingCardPlace: (a) => a(),
  });
  owner.setChannelFreshness("failed", "provider_rate_limited");
  assert.match(pill.textContent, /Slack rate-limited refreshes since at 42/);
  sideUp = true; owner.renderSideFreshness();
  assert.equal(side.textContent, pill.textContent);
});
