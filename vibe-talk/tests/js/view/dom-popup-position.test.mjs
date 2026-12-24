// Tests for the popup placement arithmetic (`#1544 documents-desktop-control-bar`):
// a popup centres over its button and is clamped inside the viewport.

import { test } from "node:test";
import assert from "node:assert/strict";

import { moduleForTests } from "../../../web/build.mjs";

const { centrePopupOver, centredPopupLeft } = await moduleForTests("src/view/dom/popup-position.ts");

test("centres the popup over the button", () => {
  assert.equal(centredPopupLeft(500, 200, 1000), 400);
});

test("clamps at the left edge", () => {
  assert.equal(centredPopupLeft(30, 200, 1000), 8);
});

test("clamps at the right edge", () => {
  assert.equal(centredPopupLeft(990, 200, 1000), 792);
});

test("a popup wider than the viewport keeps the margin", () => {
  assert.equal(centredPopupLeft(200, 500, 390), 8);
});

test("a fixed popup is centred in viewport coordinates, stale left replaced", () => {
  const popup = {
    offsetParent: null,
    ownerDocument: {
      documentElement: { clientWidth: 375 },
      defaultView: { getComputedStyle: () => ({ position: "fixed" }) },
    },
    getBoundingClientRect: () => ({ left: 20, right: 220, width: 200 }),
    style: { left: "123px", right: "8px" },
  };
  const button = { getBoundingClientRect: () => ({ left: 300, width: 60 }) };
  centrePopupOver(popup, button);
  assert.equal(popup.style.left, "167px");
  assert.equal(popup.style.right, "auto");
});

test("a popup with no offset parent and no fixed place is left alone", () => {
  const popup = {
    offsetParent: null,
    ownerDocument: {
      documentElement: { clientWidth: 375 },
      defaultView: { getComputedStyle: () => ({ position: "absolute" }) },
    },
    getBoundingClientRect: () => ({ left: 0, right: 200, width: 200 }),
    style: { left: "8px" },
  };
  centrePopupOver(popup, { getBoundingClientRect: () => ({ left: 300, width: 60 }) });
  assert.equal(popup.style.left, "8px");
});
