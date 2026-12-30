// `vibe-talk-glossary-case-sensitive`: the term matcher alone, and
// `#3456 dated-glossary-definitions`: which meaning a message's date picks.
import { test } from "node:test";
import assert from "node:assert/strict";
import { moduleForTests } from "../../../web/build.mjs";

const { glossaryDateLabel, glossaryDependencyNote, glossaryGroundingBadge, glossaryGroundingNote, glossaryGroundingOf, glossaryMatchAt, glossaryMeaningAt, glossaryMeaningNote } =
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
  // A clamped replacement is bounded by when somebody filed it, so the earlier
  // meaning doesn't call that day a redefinition.
  const clamped = { term: "moonbase", definition: "the crew", source: null, origin: "dynamic",
    meanings: [
      { definition: "the sweep", source: null, origin: "dynamic",
        from_ms: at("2026-03-01T12:00:00Z"), from_date: null, start_known: false,
        until_ms: at("2026-04-01T12:00:00Z"), until_date: null, until_known: false },
      { definition: "the crew", source: null, origin: "dynamic",
        from_ms: at("2026-04-01T12:00:00Z"), from_date: null, start_known: false,
        until_ms: null, until_date: null, until_known: false },
    ] };
  assert.match(glossaryMeaningNote(clamped, at("2026-03-15T12:00:00Z")),
    /A newer meaning was recorded Apr 1, 2026; when it took over wasn't kept\./);
  assert.doesNotMatch(glossaryMeaningNote(clamped, at("2026-03-15T12:00:00Z")), /Redefined/);
  // An older server's term has no meanings; the popover keeps its definition.
  assert.equal(glossaryMeaningAt({ term: "x", definition: "y", source: null, origin: "dynamic" }, at("2026-01-01T12:00:00Z")), null);
});

test("`#3456`: an undated learned meaning says so, rather than reading as reviewed", () => {
  const undated = { term: "zephyr", definition: "the runner cache", source: null, origin: "dynamic",
    meanings: [{ definition: "the runner cache", source: null, origin: "dynamic",
      from_ms: null, from_date: null, start_known: false, until_ms: null, until_date: null }] };
  // Silence is what a reviewed gloss gets, and this is the one meaning the
  // server can't place against a message at all.
  assert.equal(glossaryMeaningNote(undated, at("2026-02-01T12:00:00Z")),
    "This learned meaning carries no date, so the server can't say it stood when this message was written.");
  assert.equal(glossaryMeaningNote(undated, null),
    "This learned meaning carries no date; when it was recorded wasn't kept.");
  // An undated meaning in front of a dated one doesn't borrow the dated
  // one's certainty about the message either.
  const followed = { ...undated, meanings: [
    { ...undated.meanings[0], until_ms: at("2026-03-15T00:00:00Z"), until_date: "2026-03-15", until_known: true },
    { definition: "the shared runner cache", source: null, origin: "dynamic",
      from_ms: at("2026-03-15T00:00:00Z"), from_date: "2026-03-15", start_known: true,
      until_ms: null, until_date: null },
  ] };
  assert.match(glossaryMeaningNote(followed, at("2026-02-01T12:00:00Z")),
    /carries no date.*A newer meaning stands from Mar 15, 2026\./);
  assert.doesNotMatch(glossaryMeaningNote(followed, at("2026-02-01T12:00:00Z")), /What it meant/);
  // A clamped replacement behind it is a recording, not a start. The dated
  // branch always said so; the undated note used to say "stands from"
  // whatever the flag said.
  const clamped = { ...undated, meanings: [
    { ...undated.meanings[0], until_ms: at("2026-04-01T12:00:00Z"), until_date: null, until_known: false },
    { definition: "the shared runner cache", source: null, origin: "dynamic",
      from_ms: at("2026-04-01T12:00:00Z"), from_date: null, start_known: false,
      until_ms: null, until_date: null, until_known: false },
  ] };
  assert.match(glossaryMeaningNote(clamped, at("2026-02-01T12:00:00Z")),
    /carries no date.*A newer meaning was recorded Apr 1, 2026; when it took over wasn't kept\./);
  assert.doesNotMatch(glossaryMeaningNote(clamped, at("2026-02-01T12:00:00Z")), /stands from/);
  // An older server sends no flag, so the next meaning's own start answers.
  const older = { ...clamped, meanings: clamped.meanings.map(({ until_known, ...one }) => one) };
  assert.match(glossaryMeaningNote(older, at("2026-02-01T12:00:00Z")), /was recorded Apr 1, 2026/);
});

test("`#3462`: only a verdict this page knows is a verdict, and unfinished never reads as holding", () => {
  // An older server sends nothing, a newer one could send a status this page predates, and
  // neither may be guessed at: both are "wasn't checked".
  for (const held of [undefined, null, "grounded", {}, { status: "probably" }, { status: 3 }]) {
    assert.equal(glossaryGroundingOf(held), null, JSON.stringify(held));
  }
  const cut = glossaryGroundingOf({ status: "unattempted", reason: "closure_bound", unattempted: 2.7,
    at_ms: "soon", dependencies: [
      { term: "gate", status: "unattempted", reason: "closure_bound", origin: "reviewed",
        definition: "the gate", source: null, depth: 2 },
      { term: "", status: "grounded" },
      { term: "x", status: "maybe" },
      null,
    ] });
  assert.equal(cut.unattempted, 2);
  assert.equal(cut.at_ms, null);
  assert.deepStrictEqual(cut.dependencies.map((one) => one.term), ["gate"],
    "a row the page can't read isn't drawn as one it can");
  assert.match(glossaryGroundingNote(cut), /^Not fully checked —/);
  assert.equal(glossaryGroundingBadge(cut), "Not fully checked");
  assert.equal(glossaryDependencyNote(cut.dependencies[0]), "its own dependencies weren't checked");

  for (const [reason, words] of [["inaccessible_source", /can't still link/], ["cycle", /circle/],
    ["missing_dependency", /doesn't hold/], [null, /doesn't hold/]]) {
    const dangling = glossaryGroundingOf({ status: "dangling", reason, dependencies: [], unattempted: 0 });
    assert.match(glossaryGroundingNote(dangling), /^Not grounded —/);
    assert.match(glossaryGroundingNote(dangling), words);
    assert.equal(glossaryGroundingBadge(dangling), "Not grounded");
  }
  const plain = glossaryGroundingOf({ status: "grounded", dependencies: [], unattempted: 0 });
  assert.match(glossaryGroundingNote(plain), /names no glossary terms/);
  assert.equal(glossaryGroundingBadge(plain), "");
  assert.equal(glossaryGroundingBadge(null), "");
});
