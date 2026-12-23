// Tests for web/src/view/channel/targetlanding.ts (`#2617 vibe-talk-jump-target-stays-put`):
// the one landing every jump target goes through. It opens the row whole, places it through
// the caller's one placement, and only then arms the stay-put hold — and a static check that
// no other module arms that hold (the owner's one-shared-path rule, 2026-11-30).

import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync, readdirSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

import { moduleForTests } from "../../../web/build.mjs";

const CHANNEL_VIEW = await moduleForTests("src/view/channel/index.ts");
const WEB_SRC = fileURLToPath(new URL("../../../web/src", import.meta.url));

test("landOnTarget stamps the reader's jump, expands, places, then arms the hold, in that order", () => {
  const { createTargetLanding } = CHANNEL_VIEW;
  const calls = [];
  const landing = createTargetLanding({
    expand: (row) => calls.push(["expand", row.id]),
    note: (row, id) => calls.push(["note", row.id, id]),
    // `#2373`: a reply arrow or a search hit is a button, so the landing
    // itself is where the reader's move is stamped.
    noteReaderJump: (row) => calls.push(["jump", row.id]),
  });
  const row = { id: "row-1" };
  const placed = landing.landOnTarget(row, "m1", (r) => calls.push(["place", r.id]));
  assert.equal(placed, true);
  assert.deepEqual(calls, [["jump", "row-1"], ["expand", "row-1"], ["place", "row-1"], ["note", "row-1", "m1"]]);
});

test("landOnTarget with no row lands nothing and arms nothing", () => {
  const { createTargetLanding } = CHANNEL_VIEW;
  const calls = [];
  const landing = createTargetLanding({
    expand: () => calls.push("expand"),
    note: () => calls.push("note"),
    noteReaderJump: () => calls.push("jump"),
  });
  assert.equal(landing.landOnTarget(null, "m1", () => calls.push("place")), false);
  assert.equal(landing.landOnTarget(undefined, "m1", () => calls.push("place")), false);
  assert.deepEqual(calls, []);
});

test("the stay-put hold is armed only through the one target landing", () => {
  // Every source file under web/src: the old per-landing arming dep is gone entirely, and
  // the jump anchor's own note is wired only in app/main.js, into createTargetLanding.
  const files = [];
  const walk = (dir) => {
    for (const entry of readdirSync(dir, { withFileTypes: true })) {
      const path = join(dir, entry.name);
      if (entry.isDirectory()) walk(path);
      else if (/\.(ts|js)$/.test(entry.name)) files.push(path);
    }
  };
  walk(WEB_SRC);
  assert.ok(files.length > 100, "the scan read the page sources");
  for (const path of files) {
    const text = readFileSync(path, "utf8");
    assert.ok(!text.includes("noteJumpAnchor"), `${path} arms the jump hold outside targetlanding`);
    if (!path.endsWith(join("app", "main.js"))) {
      assert.ok(!/jumpAnchor\s*\.\s*note\b/.test(text), `${path} notes the jump anchor outside targetlanding`);
    }
  }
  const main = readFileSync(join(WEB_SRC, "app", "main.js"), "utf8");
  assert.ok(main.includes("createTargetLanding"), "main wires the one target landing");
});
