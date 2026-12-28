// `vibe-talk-glossary-case-sensitive`: the term matcher alone, and
// `#3456 dated-glossary-definitions`: which meaning a message's date picks.
import { test } from "node:test";
import assert from "node:assert/strict";
import { moduleForTests } from "../../../web/build.mjs";

const { glossaryDateLabel, glossaryMatchAt, glossaryMeaningAt, glossaryMeaningNote } =
  await moduleForTests("src/view/channel/glossarypanel.ts");

test("`vibe-talk-glossary-case-sensitive`: Discuss links capitalized only, other terms unchanged", () => {
  const discuss = { term: "Discuss", case_sensitive: true };
  assert.equal(glossaryMatchAt("we discuss it, then Discuss briefs us", discuss), 20);
  assert.equal(glossaryMatchAt("we discuss it", discuss), -1);
  assert.equal(glossaryMatchAt("DISCUSS", discuss), -1);
  assert.equal(glossaryMatchAt("the Jitter", { term: "jitter" }), 4);
  assert.equal(glossaryMatchAt("the Jitter", { term: "jitter", case_sensitive: false }), 4);
});

const at = (iso) => Date.parse(iso);
const moonbase = {
  term: "moonbase",
  definition: "the crew that runs the sweep",
  source: null,
  origin: "dynamic",
  meanings: [
    { definition: "the nightly sweep", source: null, origin: "dynamic",
      from_ms: at("2026-01-10T12:00:00Z"), from_date: null, start_known: true,
      until_ms: at("2026-03-15T00:00:00Z"), until_date: "2026-03-15", dependencies: [], uses: 1 },
    { definition: "the crew that runs the sweep", source: null, origin: "dynamic",
      from_ms: at("2026-03-15T00:00:00Z"), from_date: "2026-03-15", start_known: true,
      until_ms: null, until_date: null, dependencies: [], uses: 1 },
  ],
};

test("`#3456`: an old message gets the meaning it had when it was written", () => {
  assert.equal(glossaryMeaningAt(moonbase, at("2026-02-01T12:00:00Z")).meaning.definition, "the nightly sweep");
  assert.equal(glossaryMeaningAt(moonbase, at("2026-03-25T12:00:00Z")).meaning.definition, "the crew that runs the sweep");
  // The boundary itself belongs to the newer meaning, as it does on the server.
  assert.equal(glossaryMeaningAt(moonbase, at("2026-03-15T00:00:00Z")).meaning.definition, "the crew that runs the sweep");
  assert.match(glossaryMeaningNote(moonbase, at("2026-02-01T12:00:00Z")),
    /What it meant when this message was written\. Redefined Mar 15, 2026\./);
  assert.equal(glossaryMeaningNote(moonbase, at("2026-03-25T12:00:00Z")), "Redefined Mar 15, 2026.");
  // No date for the message means the standing meaning, without a claim.
  assert.equal(glossaryMeaningAt(moonbase, null).meaning.definition, "the crew that runs the sweep");
  // A message older than every definition still gets the earliest gloss, said out loud.
  const earliest = glossaryMeaningAt(moonbase, at("2026-01-01T12:00:00Z"));
  assert.equal(earliest.beforeFirst, true);
  assert.match(glossaryMeaningNote(moonbase, at("2026-01-01T12:00:00Z")), /First defined Jan 10, 2026, after this message\./);
});

test("`#3456`: reviewed wins at every date and recording never reads as a definition date", () => {
  const reviewed = { term: "gate", definition: "the validation gate", source: null, origin: "reviewed",
    meanings: [{ definition: "the validation gate", source: null, origin: "reviewed",
      from_ms: null, from_date: null, start_known: false, until_ms: null, until_date: null }] };
  for (const when of ["2020-01-01T12:00:00Z", "2026-02-01T12:00:00Z", "2030-01-01T12:00:00Z"]) {
    assert.equal(glossaryMeaningAt(reviewed, at(when)).meaning.definition, "the validation gate");
    assert.equal(glossaryMeaningNote(reviewed, at(when)), "");
  }
  const migrated = { term: "zephyr", definition: "the runner cache", source: null, origin: "dynamic",
    meanings: [{ definition: "the runner cache", source: null, origin: "dynamic",
      from_ms: at("2026-02-01T12:00:00Z"), from_date: null, start_known: false,
      until_ms: null, until_date: null }] };
  assert.match(glossaryMeaningNote(migrated, at("2026-03-01T12:00:00Z")),
    /Recorded Feb 1, 2026; earlier history wasn't kept\./);
  assert.match(glossaryMeaningNote(migrated, at("2026-01-01T12:00:00Z")), /may not be what it meant here/);
  // A named date is shown as written, whatever zone the reader is in.
  assert.equal(glossaryDateLabel(at("2026-03-15T00:00:00Z"), "2026-03-15"), "Mar 15, 2026");
  // An older server's term has no meanings; the popover keeps its definition.
  assert.equal(glossaryMeaningAt({ term: "x", definition: "y", source: null, origin: "dynamic" }, at("2026-01-01T12:00:00Z")), null);
});
