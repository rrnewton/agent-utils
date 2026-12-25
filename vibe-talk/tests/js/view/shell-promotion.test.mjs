// Tests for web/src/view/shell/promotion.ts (`#1470 toolbar-dynamic-promotion`, amended by
// `#1502 discuss-button-pinned-regression`): the pure fit decision fed measured widths, and
// the controller over a fake bar — no action listed twice in any state, a promoted item is
// the menu's own element, state included, and Discuss pinned to the bar at any overflow.
// Run with the other module suites: node --test tests/js/view/shell-promotion.test.mjs

import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

import { moduleForTests } from "../../../web/build.mjs";

const PROMOTION = await moduleForTests("src/view/shell/promotion.ts");
const { decidePromotion, createPromotion, PROMOTION_ORDER, MENU_ORDER } = PROMOTION;

/** Candidates at fixed measured widths, in the owner's priority order. Discuss is not
 * among them: `#1502` pins it to the bar, so only these three promote by measured fit. */
function candidates(overrides = {}) {
  const widths = { folding: 260, summaries: 95 };
  return PROMOTION_ORDER.map((key) => ({
    key,
    width: overrides[key]?.width ?? widths[key],
    available: overrides[key]?.available ?? true,
  }));
}

test("#1502: Discuss is not a promotion candidate at all", () => {
  assert.deepStrictEqual([...PROMOTION_ORDER], ["folding", "summaries"]);
});

test("#1470: with room for everything, every candidate is promoted in priority order", () => {
  const promoted = decidePromotion(600, candidates(), new Set());
  assert.deepStrictEqual([...promoted], [...PROMOTION_ORDER]);
});

test("#1470: with room for some, a prefix is promoted and the tail stays in the menu", () => {
  // The 260-wide folding slot fits 300; adding Summaries does not.
  const promoted = decidePromotion(300, candidates(), new Set());
  assert.deepStrictEqual([...promoted], ["folding"]);
});

test("#1470: with room for none, nothing is promoted — the phone's ordinary state", () => {
  const promoted = decidePromotion(50, candidates(), new Set());
  assert.deepStrictEqual([...promoted], []);
});

test("#1470: an unavailable candidate is never promoted, however wide the bar", () => {
  const promoted = decidePromotion(900, candidates({ folding: { available: false } }), new Set());
  assert.deepStrictEqual([...promoted], ["summaries"]);
});

test("#1470: hysteresis holds a promoted set inside the slack instead of flickering", () => {
  const all = new Set(PROMOTION_ORDER);
  const total = 260 + 95;
  // Ten pixels short: inside the slack, nothing moves.
  assert.deepStrictEqual([...decidePromotion(total - 10, candidates(), all)], [...PROMOTION_ORDER]);
  // Forty short: past the slack, the lowest priority goes back to the menu.
  assert.deepStrictEqual(
    [...decidePromotion(total - 40, candidates(), all)],
    ["folding"],
  );
  // And from the menu side, that same width does not promote it straight back.
  const demoted = new Set(["folding"]);
  assert.deepStrictEqual([...decidePromotion(total - 40, candidates(), demoted)], [...demoted]);
});

/** A minimal element: children, parentage, classes and a fixed layout width. */
class FakeEl {
  constructor(id, width = 0) {
    this.id = id;
    this.width = width;
    this.hidden = false;
    this.children = [];
    this.parentNode = null;
    this.style = {};
    const classes = new Set();
    this.classList = {
      add: (name) => classes.add(name),
      remove: (name) => classes.delete(name),
      contains: (name) => classes.has(name),
    };
  }
  get offsetWidth() { return this.hidden ? 0 : this.width; }
  get clientWidth() { return this.width; }
  get nextElementSibling() {
    if (!this.parentNode) return null;
    const siblings = this.parentNode.children;
    const index = siblings.indexOf(this);
    return index >= 0 && index + 1 < siblings.length ? siblings[index + 1] : null;
  }
  appendChild(child) {
    child.remove();
    child.parentNode = this;
    this.children.push(child);
    return child;
  }
  insertBefore(child, anchor) {
    child.remove();
    child.parentNode = this;
    const index = anchor ? this.children.indexOf(anchor) : -1;
    if (index >= 0) this.children.splice(index, 0, child);
    else this.children.push(child);
    return child;
  }
  remove() {
    if (!this.parentNode) return;
    const siblings = this.parentNode.children;
    const index = siblings.indexOf(this);
    if (index >= 0) siblings.splice(index, 1);
    this.parentNode = null;
  }
}

/** A fake bar: a pack with two standing members, the menu with its items, Discuss in both. */
function fakeBar(packWidth) {
  const els = new Map();
  const make = (id, width = 0) => {
    const element = new FakeEl(id, width);
    els.set(id, element);
    return element;
  };
  const pack = make("bar-pack", packWidth);
  const menu = make("action-menu", 0);
  make("control-bar", packWidth);
  pack.appendChild(make("discord-channel", 120));
  pack.appendChild(make("thread-select", 100));
  pack.appendChild(make("discuss-open", 90));
  for (const [id, width] of [["expand-all", 85], ["collapse-all", 95], ["todo-filter", 80], ["summarise", 95], ["discuss-menu-open", 90], ["reader-box", 0], ["docs-show-hidden", 0], ["action-menu-empty", 0]]) {
    menu.appendChild(make(id, width));
  }
  let view = "discord";
  const promotion = createPromotion({
    el: (id) => els.get(id),
    screen: () => "main",
    view: () => view,
    renderActionMenu: () => {},
  });
  return { els, pack, menu, promotion, setView: (next) => { view = next; } };
}

/** The no-duplicates invariant: every movable stands in exactly one home; Discuss shows exactly one face. */
function assertNeverTwice({ els, pack, menu }) {
  for (const id of ["todo-filter", "expand-all", "collapse-all", "summarise"]) {
    const homes = [pack, menu].filter((home) => home.children.includes(els.get(id)));
    assert.equal(homes.length, 1, `${id} stood in ${homes.length} places`);
  }
  const shown = ["discuss-open", "discuss-menu-open"].filter((id) => !els.get(id).hidden);
  assert.equal(shown.length, 1, `Discuss showed as ${shown.join(", ") || "nothing"}`);
}

test("#1470: a wide bar promotes every action onto the toolbar, none left listed in the menu", () => {
  const bar = fakeBar(900);
  bar.promotion.refresh();
  assertNeverTwice(bar);
  for (const id of ["todo-filter", "expand-all", "collapse-all", "summarise"]) {
    assert.equal(bar.els.get(id).parentNode, bar.pack, `${id} was not promoted`);
  }
  assert.equal(bar.els.get("discuss-open").hidden, false);
  assert.equal(bar.els.get("discuss-menu-open").hidden, true);
});

test("#1502: a narrow bar keeps the actions in the menu and Discuss stays pinned on the bar", () => {
  const bar = fakeBar(260);
  bar.promotion.refresh();
  assertNeverTwice(bar);
  for (const id of ["todo-filter", "expand-all", "collapse-all", "summarise"]) {
    assert.equal(bar.els.get(id).parentNode, bar.menu, `${id} left the menu`);
  }
  assert.equal(bar.els.get("discuss-open").hidden, false, "Discuss was demoted off the bar");
  assert.equal(bar.els.get("discuss-menu-open").hidden, true, "Discuss is listed in the menu while on the bar");
});

test("#1502: the controller never demotes Discuss at any overflow, and the menu never lists it meanwhile", () => {
  // Every pack width from roomy to nothing, then back up: the owner's report was
  // Hide reader then Show reader shrinking the bar's free room on a phone, so the
  // sweep walks the width down and up again rather than sampling two endpoints.
  const bar = fakeBar(900);
  for (const width of [900, 640, 460, 355, 260, 200, 120, 60, 0, 60, 260, 900]) {
    bar.pack.width = width;
    bar.promotion.refresh();
    assert.equal(bar.els.get("discuss-open").hidden, false,
      `at pack width ${width} Discuss left the bar`);
    assert.equal(bar.els.get("discuss-menu-open").hidden, true,
      `at pack width ${width} the menu listed Discuss while the bar has it`);
    assertNeverTwice(bar);
  }
});

test("#1470: promotion moves the menu's own element — its state is the same element's state", () => {
  const bar = fakeBar(900);
  const fold = bar.els.get("todo-filter");
  fold.pressed = "true";
  bar.promotion.refresh();
  assert.equal(bar.pack.children.at(-1) === fold || bar.pack.children.includes(fold), true);
  assert.equal(fold.pressed, "true", "the promoted toggle lost its state");
  bar.pack.width = 260;
  bar.promotion.refresh();
  assert.equal(fold.parentNode, bar.menu, "demotion did not return the element to the menu");
  assert.equal(fold.pressed, "true", "the demoted toggle lost its state");
  assertNeverTwice(bar);
});

test("#3448 reader-bar-view-buttons: a promote/demote cycle restores the menu's canonical order, folding actions together", () => {
  // The owner's hamburger read Expand all, Summaries, Fold read on a phone,
  // and a desk was worse: each demoted item looked for the sibling it had
  // at startup, that sibling had usually moved too, and Expand and
  // Collapse landed after the empty line. Order is the menu's contract,
  // not whatever a resize happens to leave behind.
  const bar = fakeBar(900);
  const order = () => bar.menu.children.map((child) => child.id);
  const canonical = ["expand-all", "collapse-all", "todo-filter", "summarise",
    "discuss-menu-open", "reader-box", "docs-show-hidden", "action-menu-empty"];
  assert.deepStrictEqual(order(), canonical, "the fixture doesn't start canonical");
  bar.promotion.refresh();
  assertNeverTwice(bar);
  // Demote everything, then promote and demote a prefix, then scramble the
  // widths through partial states: whatever the path, the resting menu is
  // the same menu.
  for (const width of [260, 900, 460, 260, 640, 355, 260]) {
    bar.pack.width = width;
    bar.promotion.refresh();
    assertNeverTwice(bar);
  }
  assert.deepStrictEqual(order(), canonical,
    `the menu the reader sees isn't canonical: ${order().join(", ")}`);
  const folding = order().filter((id) => ["expand-all", "collapse-all", "todo-filter"].includes(id));
  assert.deepStrictEqual(folding, ["expand-all", "collapse-all", "todo-filter"]);
  assert.equal(order().indexOf("todo-filter") - order().indexOf("expand-all"), 2,
    "something stands between the folding actions");
});

test("#3448: a redraw with the menu already canonical moves no element", () => {
  // Re-appending standing nodes on every refresh would take the focus off
  // an item a keyboard reader is on, so the order is restored only where
  // it actually differs.
  const bar = fakeBar(260);
  bar.promotion.refresh();
  let moves = 0;
  const append = bar.menu.appendChild.bind(bar.menu);
  bar.menu.appendChild = (child) => { moves += 1; return append(child); };
  const insert = bar.menu.insertBefore.bind(bar.menu);
  bar.menu.insertBefore = (child, anchor) => { moves += 1; return insert(child, anchor); };
  bar.promotion.refresh();
  bar.promotion.refresh();
  assert.equal(moves, 0, `a canonical menu was rebuilt ${moves} time(s)`);
});

test("#3448: the folding actions promote as one slot, never split between bar and menu", () => {
  // Room for Fold read alone used to put it on the bar while Expand all
  // stayed in the hamburger, which is the split the owner saw. At every
  // width the three share a home.
  const bar = fakeBar(900);
  for (const width of [900, 700, 640, 560, 460, 355, 260, 460, 900]) {
    bar.pack.width = width;
    bar.promotion.refresh();
    const homes = new Set(["expand-all", "collapse-all", "todo-filter"]
      .map((id) => bar.els.get(id).parentNode));
    assert.equal(homes.size, 1, `at pack width ${width} the folding actions split`);
    assertNeverTwice(bar);
  }
});

test("#3448: MENU_ORDER names every hamburger child the markup draws, in its order", () => {
  // The constant is a second copy of the markup's order, as mu-shadow's
  // cold delta noted: a future menu child nobody lists here would stand
  // ahead of the restored ones after a demotion. This is the guard.
  const html = readFileSync(new URL("../../../web/voice.html", import.meta.url), "utf8");
  const start = html.indexOf('id="action-menu"');
  assert.ok(start > 0, "the hamburger isn't in the markup");
  const rest = html.slice(start);
  // Direct children by indentation: the menu's own items sit at twelve
  // spaces, and the Reader box's buttons deeper than that.
  const children = [];
  for (const line of rest.split("\n").slice(1)) {
    if (/^ {10}<\/div>/.test(line)) break;
    const found = /^ {12}<[a-z]+[^>]*\bid="([\w-]+)"/.exec(line);
    if (found) children.push(found[1]);
  }
  assert.deepStrictEqual(children, [...MENU_ORDER],
    "voice.html's hamburger and MENU_ORDER have come apart");
});
