// `#3302 iphone-keyboard`: both engines' rect models calibrate to the same visible band.

import { test } from "node:test";
import assert from "node:assert/strict";

import { moduleForTests } from "../../../web/build.mjs";

const { calibrateVisibleBand, documentBottomFromRect, documentTopFromRect, fixedTopFromRect, rectWithinBand } =
  await moduleForTests("src/view/dom/viewport.ts");

const phone = { viewport: { height: 450, width: 390, offsetTop: 200 }, scrollY: 0, clientHeight: 844, clientWidth: 390 };

test("WebKit rects follow the pan, so the band starts at zero", () => {
  const band = calibrateVisibleBand({ ...phone, rootTop: -200 });
  assert.equal(band.top, 0);
  assert.equal(band.bottom, 450);
  assert.equal(fixedTopFromRect(band, 450), 650);
  assert.equal(documentTopFromRect(band, 450), 650);
  assert.equal(documentBottomFromRect(band, 450), 194);
});

test("Chrome rects stay with the layout, so the band starts at the pan", () => {
  const band = calibrateVisibleBand({ ...phone, rootTop: 0 });
  assert.equal(band.top, 200);
  assert.equal(band.bottom, 650);
  assert.equal(fixedTopFromRect(band, 650), 650);
  assert.equal(documentBottomFromRect(band, 650), 194);
});

test("a scrolled document calibrates the same way in both models", () => {
  assert.equal(calibrateVisibleBand({ ...phone, scrollY: 100, rootTop: -300 }).top, 0);
  assert.equal(calibrateVisibleBand({ ...phone, scrollY: 100, rootTop: -100 }).top, 200);
});

test("resizes-content with a taller containing block keeps the block as the base", () => {
  const band = calibrateVisibleBand({ viewport: { height: 328, offsetTop: 98 }, rootTop: -98, scrollY: 0, clientHeight: 426, innerHeight: 328 });
  assert.equal(band.bottom, 328);
  assert.equal(documentBottomFromRect(band, 328), 0);
});

test("a partly covered Send is not within the band", () => {
  const band = calibrateVisibleBand({ ...phone, rootTop: -200 });
  assert.equal(rectWithinBand(band, { top: 447, bottom: 491 }), false);
  assert.equal(rectWithinBand(band, { top: 400, bottom: 444 }), true);
});
