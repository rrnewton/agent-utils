// `vibe-talk-glossary-case-sensitive`: the term matcher alone.
import { test } from "node:test";
import assert from "node:assert/strict";
import { moduleForTests } from "../../../web/build.mjs";

const { glossaryMatchAt } = await moduleForTests("src/view/channel/glossarypanel.ts");

test("`vibe-talk-glossary-case-sensitive`: Discuss links capitalized only, other terms unchanged", () => {
  const discuss = { term: "Discuss", case_sensitive: true };
  assert.equal(glossaryMatchAt("we discuss it, then Discuss briefs us", discuss), 20);
  assert.equal(glossaryMatchAt("we discuss it", discuss), -1);
  assert.equal(glossaryMatchAt("DISCUSS", discuss), -1);
  assert.equal(glossaryMatchAt("the Jitter", { term: "jitter" }), 4);
  assert.equal(glossaryMatchAt("the Jitter", { term: "jitter", case_sensitive: false }), 4);
});
