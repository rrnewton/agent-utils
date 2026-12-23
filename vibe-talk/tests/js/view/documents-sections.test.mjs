// Tests for the Documents navigator's section model (`#1508
// documents-scrubber-multilevel` for the tree and numbers, `#1541
// documents-nav-outline-tree` for the scrubber rows): the normalized
// section tree over the ONE block model (`blocks.ts`), its numbers
// (title rule, skipped levels, Introduction, the author's numbers
// winning), and the scrubber's rows — the top row a varying-depth slice
// through the tree (`#3397 frontier-top-row`), chunk order below it (a
// table between its neighbours), one block per chunk.
// Pure over the
// blocks, held here without a reader.

import { test } from "node:test";
import assert from "node:assert/strict";

import { moduleForTests } from "../../../web/build.mjs";

const BLOCKS = await moduleForTests("src/view/documents/blocks.ts");
const SECTIONS = await moduleForTests("src/view/documents/sections.ts");

function model(markdown) {
  const blocks = BLOCKS.documentReadBlocks(markdown);
  return { blocks, model: SECTIONS.buildSections(blocks) };
}

function numbers(markdown) {
  return model(markdown).model.sections.map((section) => section.number);
}

test("sections: the title is not numbered and its level is dropped", () => {
  const markdown = "# Field notes\n\nOpening words.\n\n## Alpha\n\nBody.\n\n## Beta\n\nMore.\n";
  const { model: built } = model(markdown);
  assert.equal(built.titleBlock, 0);
  assert.deepEqual(numbers(markdown), ["0", "1", "2"]);
  assert.deepEqual(built.sections.map((s) => s.title), ["Introduction", "Alpha", "Beta"]);
});

test("sections: no title where two headings share the top level", () => {
  const markdown = "# Alpha\n\nBody.\n\n# Beta\n\nMore.\n";
  assert.deepEqual(numbers(markdown), ["1", "2"]);
});

test("sections: skipped source levels collapse to ancestor rank", () => {
  const markdown = "# T\n\n## Alpha\n\n#### Deep\n\n#### Deep two\n\n## Beta\n";
  const { model: built } = model(markdown);
  assert.deepEqual(built.sections.map((s) => [s.number, s.depth]), [["1", 0], ["1.1", 1], ["1.2", 1], ["2", 0]]);
});

test("sections: text before the first section is Introduction, number 0", () => {
  const { model: built } = model("# T\n\nLoose words first.\n\n## Alpha\n\nBody.\n");
  const intro = built.sections[0];
  assert.equal(intro.number, "0");
  assert.equal(intro.title, "Introduction");
  assert.equal(intro.headingBlock, null);
  assert.equal(SECTIONS.blockAddress(built, intro.start + 1), "0 ¶ 1");
});

test("sections: author numbers win (3., 3.2, III., A.)", () => {
  assert.deepEqual(numbers("# T\n\n## 3. Alpha\n\nx\n\n## 4. Beta\n\ny\n"), ["3", "4"]);
  assert.deepEqual(numbers("# T\n\n## One\n\n### 3.1 Deep\n\nx\n\n### 3.2 Deep two\n\ny\n"), ["1", "3.1", "3.2"]);
  assert.deepEqual(numbers("# T\n\n## III. Alpha\n\nx\n\n## IV. Beta\n\ny\n"), ["III", "IV"]);
  assert.deepEqual(numbers("# T\n\n## A. Alpha\n\nx\n\n## B. Beta\n\ny\n"), ["A", "B"]);
});

test("sections: author numbers win per level only", () => {
  // One unnumbered heading at the level defeats the author's numbers there.
  const markdown = "# T\n\n## 3. Alpha\n\nx\n\n## Beta\n\ny\n";
  assert.deepEqual(numbers(markdown), ["1", "2"]);
  // A computed parent still prefixes an author's dotted child coherently.
  const mixed = model("# T\n\n## Alpha\n\n### 3.1 Deep\n\nx\n");
  assert.equal(mixed.model.sections[1].number, "3.1");
});

test("sections: authorNumberOf rejects years and invalid roman", () => {
  assert.equal(SECTIONS.authorNumberOf("2024 in review"), null);
  assert.equal(SECTIONS.authorNumberOf("IIII. Wrong"), null);
  assert.equal(SECTIONS.authorNumberOf("Plain heading"), null);
  assert.equal(SECTIONS.authorNumberOf("3.2 Dotted"), "3.2");
  assert.equal(SECTIONS.authorNumberOf("A) Lettered"), "A");
});

test("sections: addresses name the section and block", () => {
  const { blocks, model: built } = model("# T\n\n## Alpha\n\nFirst.\n\nSecond.\n\n## Beta\n\nThird.\n");
  const beta = built.sections.find((s) => s.title === "Beta");
  assert.equal(SECTIONS.blockAddress(built, beta.start + 1), "2 ¶ 1");
  assert.equal(SECTIONS.sectionIndexAt(built, blocks.length - 1), built.sections.indexOf(beta));
});

function bigDocument() {
  // Hundreds of blocks, nested sections, one huge leaf section.
  const lines = ["# Big document", "", "Intro paragraph.", ""];
  for (let s = 1; s <= 12; s += 1) {
    lines.push(`## Section ${s}`, "");
    for (let ss = 1; ss <= 3; ss += 1) {
      lines.push(`### Section ${s}.${ss}`, "");
      const count = s === 3 && ss === 2 ? 118 : 6;
      for (let b = 0; b < count; b += 1) lines.push(`Paragraph ${s}.${ss} number ${b} with enough words to weigh something in the balance of the row.`, "");
    }
  }
  return lines.join("\n");
}

test("sections: a large document numbers nested sections in order", () => {
  const { blocks, model: built } = model(bigDocument());
  assert.ok(blocks.length > 300, `expected hundreds of blocks, got ${blocks.length}`);
  const deep = built.sections.find((s) => s.title === "Section 3.2");
  assert.equal(deep.number, "3.2");
  assert.ok(deep.end - deep.start > 100, "the huge leaf section holds its blocks");
});

test("sections: winning author numbers leave bare titles (`#2266`)", () => {
  const dotted = model("# T\n\n## 3. Alpha\n\nx\n\n## 4. Beta\n\ny\n");
  assert.deepEqual(dotted.model.sections.map((s) => [s.number, s.title]), [["3", "Alpha"], ["4", "Beta"]]);
  const deep = model("# T\n\n## One\n\n### 3.1 Deep\n\nx\n\n### 3.2 Deep two\n\ny\n");
  assert.deepEqual(deep.model.sections.map((s) => [s.number, s.title]),
    [["1", "One"], ["3.1", "Deep"], ["3.2", "Deep two"]], "a winning dotted number is not said twice");
  // A number that did not win its level stays part of the heading's words.
  const mixed = model("# T\n\n## 3. Alpha\n\nx\n\n## Beta\n\ny\n");
  assert.deepEqual(mixed.model.sections.map((s) => [s.number, s.title]), [["1", "3. Alpha"], ["2", "Beta"]]);
  assert.equal(SECTIONS.bareHeadingTitle("Plain heading"), "Plain heading");
  assert.equal(SECTIONS.bareHeadingTitle("2024 in review"), "2024 in review");
});

test("sections: a heading addresses as its section, its first block as paragraph 1 (`#2266`)", () => {
  const { model: built } = model("# T\n\n## Alpha\n\nFirst.\n\nSecond.\n\n## Beta\n\nThird.\n");
  const beta = built.sections.find((s) => s.title === "Beta");
  assert.equal(SECTIONS.blockAddress(built, beta.start), "2", "the heading itself is the section");
  assert.equal(SECTIONS.blockAddress(built, beta.start + 1), "2 ¶ 1", "the first body block is paragraph 1");
});

test("scrubber: the top row slices the tree at the read, one current (`#3397`)", () => {
  const { blocks, model: built } = model(bigDocument());
  const inDeep = built.sections.find((s) => s.title === "Section 3.2");
  const nav = SECTIONS.buildScrubberNav(blocks, built, inDeep.start + 5);
  assert.equal(nav.address.startsWith("3.2 ¶"), true, `address is ${nav.address}`);
  assert.equal(built.sections[nav.currentSection].number, "3.2");
  // Every top-level section stands in the row; only section 3, which
  // holds the read, opens to show the current section and its neighbours.
  assert.deepEqual(rowOf(nav, built),
    ["0", "1", "2", "3", "3.1", "3.2", "3.3", "4", "5", "6", "7", "8", "9", "10", "11", "12"]);
  assert.deepEqual(nav.sections.filter((c) => c.current).map((c) => c.number), ["3.2"],
    "exactly one current section");
  for (const cell of nav.sections) {
    assert.equal(cell.kind, "section");
    assert.equal(cell.start, built.sections[cell.sectionIndex].start, "a label names its exact tap target");
    assert.equal(cell.title, built.sections[cell.sectionIndex].title);
  }
});

// `#3397 frontier-top-row`: a document deep and wide enough for the
// owner's own example. Fifteen top-level sections; 13 has six children,
// 13.1 five and 13.3 six; 14 has two children and grandchildren of its
// own, and every other section has children too, so a row that wrongly
// expands one is caught by name. Each section carries a paragraph of its
// own before its children, so the read can stand in a parent itself.
function frontierDocument() {
  const lines = ["# Frontier", "", "Opening words.", ""];
  for (let s = 1; s <= 15; s += 1) {
    lines.push(`## Part ${s}`, "", `Part ${s} opening words.`, "");
    const children = s === 13 ? 6 : 2;
    for (let ss = 1; ss <= children; ss += 1) {
      lines.push(`### Part ${s}.${ss}`, "", `Part ${s}.${ss} opening words.`, "");
      const grandchildren = (s === 13 && ss === 1) ? 5
        : (s === 13 && ss === 3) ? 6
          : (s === 14 && ss === 1) ? 2
            : (s === 14 && ss === 2) ? 1 : 0;
      for (let sss = 1; sss <= grandchildren; sss += 1) {
        lines.push(`#### Part ${s}.${ss}.${sss}`, "", `Part ${s}.${ss}.${sss} opening words.`, "");
      }
    }
  }
  return lines.join("\n");
}

/** The top row as words: section numbers, and `…(hidden…)` per ellipsis. */
function rowOf(nav, built) {
  return nav.sections.map((cell) => (cell.kind === "ellipsis"
    ? `…(${cell.hidden.map((at) => built.sections[at].number).join(",")})`
    : cell.number));
}

/** The row while the read stands in `number`'s own paragraph. */
function rowReading(number, markdown = frontierDocument()) {
  const { blocks, model: built } = model(markdown);
  const section = built.sections.find((s) => s.number === number);
  assert.ok(section, `no section ${number} in the fixture`);
  const nav = SECTIONS.buildScrubberNav(blocks, built, section.start + 1);
  return { blocks, built, nav, row: rowOf(nav, built) };
}

const ROOTS = ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9", "10", "11", "12", "13", "14", "15"];

test("frontier: 13.1.2 keeps its neighbours, then 13.2, then 14 whole (`#3397`)", () => {
  const { nav, row } = rowReading("13.1.2");
  // The owner's example: predecessor, current and successor, an
  // ellipsis beyond them, the successor aunt 13.2 with her own hidden
  // run, and 14 with neither 14.1 nor 14.1.1 beside it.
  assert.deepEqual(row, [
    ...ROOTS.slice(0, 14),
    "13.1", "13.1.1", "13.1.2", "13.1.3", "…(13.1.4,13.1.5)", "13.2", "…(13.3,13.4,13.5,13.6)",
    "14", "15",
  ]);
  assert.deepEqual(nav.sections.filter((c) => c.current).map((c) => c.number), ["13.1.2"]);
});

test("frontier: the backwards side mirrors the forwards one exactly (`#3397`)", () => {
  const { built, nav, row } = rowReading("13.3.4");
  assert.deepEqual(row, [
    ...ROOTS.slice(0, 14),
    "…(13.1)", "13.2", "13.3",
    "…(13.3.1,13.3.2)", "13.3.3", "13.3.4", "13.3.5", "…(13.3.6)",
    "13.4", "…(13.5,13.6)",
    "14", "15",
  ]);
  // Exactly one hidden section still takes an ellipsis on each side
  // (13.1 behind, 13.3.6 ahead), and the row never doubles an ellipsis.
  for (let at = 1; at < nav.sections.length; at += 1) {
    assert.ok(!(nav.sections[at].kind === "ellipsis" && nav.sections[at - 1].kind === "ellipsis"),
      "two ellipses stand in a row");
  }
  // Heard marking follows the same mirror: what stands wholly before
  // the read is heard, ancestors and what follows are not.
  const byWord = new Map(nav.sections.map((cell, at) => [row[at], cell]));
  for (const word of ["12", "…(13.1)", "13.2", "…(13.3.1,13.3.2)", "13.3.3"]) {
    assert.equal(byWord.get(word).heard, true, `${word} should stand heard`);
  }
  for (const word of ["13", "13.3", "13.3.4", "13.3.5", "…(13.3.6)", "13.4", "14"]) {
    assert.equal(byWord.get(word).heard, false, `${word} should not stand heard`);
  }
  assert.equal(built.sections[nav.currentSection].number, "13.3.4");
});

test("frontier: an ellipsis presses to the hidden section nearest the window (`#3397`)", () => {
  const { built, nav, row } = rowReading("13.3.4");
  const ellipses = nav.sections.filter((cell) => cell.kind === "ellipsis");
  assert.deepEqual(ellipses.map((cell) => built.sections[cell.target].number),
    ["13.1", "13.3.2", "13.3.6", "13.5"],
    "backwards the last hidden section, forwards the first");
  for (const cell of ellipses) {
    assert.equal(cell.start, built.sections[cell.target].start,
      "an ellipsis names its exact tap target");
    assert.ok(cell.hidden.includes(cell.target), "the target stands in the hidden run");
    assert.equal(cell.current, false);
  }
  assert.ok(row.includes("…(13.3.1,13.3.2)"));
  // Pressing on from the window reaches the edge: 13.3.2's own row
  // shows 13.3.1, so no section hides beyond repeated presses.
  assert.ok(rowReading("13.3.2").row.includes("13.3.1"));
  assert.ok(rowReading("13.5").row.includes("13.6"));
});

test("frontier: edges and missing siblings invent no cells (`#3397`)", () => {
  // A first sibling has no predecessor or backwards ellipsis; a last
  // one mirrors it.
  assert.deepEqual(rowReading("13.3.1").row.slice(14),
    ["…(13.1)", "13.2", "13.3", "13.3.1", "13.3.2", "…(13.3.3,13.3.4,13.3.5,13.3.6)", "13.4", "…(13.5,13.6)", "14", "15"]);
  assert.deepEqual(rowReading("13.3.6").row.slice(14),
    ["…(13.1)", "13.2", "13.3", "…(13.3.1,13.3.2,13.3.3,13.3.4)", "13.3.5", "13.3.6", "13.4", "…(13.5,13.6)", "14", "15"]);
  // Four siblings around the current one: the window and one ellipsis
  // cover them, with nothing invented on the short side.
  assert.deepEqual(rowReading("13.3.3").row.slice(17, 22),
    ["…(13.3.1)", "13.3.2", "13.3.3", "13.3.4", "…(13.3.5,13.3.6)"]);
  // An only child stands alone at its level, without an ellipsis.
  const only = rowReading("14.2.1").row;
  assert.deepEqual(only, [...ROOTS.slice(0, 15), "14.1", "14.2", "14.2.1", "15"]);
  // The Introduction and a top-level parent are themselves top-level:
  // the row is the top level whole, nothing expanded.
  assert.deepEqual(rowReading("0").row, ROOTS);
  assert.deepEqual(rowReading("13").row, ROOTS);
  // A short document: two children never need an ellipsis.
  const small = "# T\n\n## One\n\nWords.\n\n### One one\n\nWords.\n\n### One two\n\nWords.\n\n## Two\n\nWords.\n";
  assert.deepEqual(rowReading("1.1", small).row, ["1", "1.1", "1.2", "2"]);
  assert.deepEqual(rowReading("2", small).row, ["1", "2"]);
});

test("frontier: 14 expands as the read crosses into it (`#3397`)", () => {
  const { blocks, built } = rowReading("14");
  const at = (number, offset) => {
    const section = built.sections.find((s) => s.number === number);
    return rowOf(SECTIONS.buildScrubberNav(blocks, built, section.start + offset), built);
  };
  // A press on 14 starts at its heading with the row still top-level;
  // its own paragraph changes nothing, 14.1's heading opens 14 (its
  // grandchildren still hidden), and 14.1.1 opens 14.1 in turn.
  assert.deepEqual(at("14", 0), ROOTS, "the heading itself");
  assert.deepEqual(at("14", 1), ROOTS, "14's own first chunk");
  assert.deepEqual(at("14.1", 0), [...ROOTS.slice(0, 15), "14.1", "14.2", "15"]);
  assert.deepEqual(at("14.1.1", 0), [...ROOTS.slice(0, 15), "14.1", "14.1.1", "14.1.2", "14.2", "15"]);
  // Stepping back out closes it by the same rule, with no memory.
  assert.deepEqual(at("14.1", 1), [...ROOTS.slice(0, 15), "14.1", "14.2", "15"]);
});

test("frontier: depth beyond two, heading-only parents, and the author's numbers (`#3397`)", () => {
  // Four levels with no paragraphs of their own: each parent's heading
  // is its only chunk, and the read standing on the deepest heading
  // still expands exactly its ancestors.
  const bare = [
    "# T", "",
    "## One", "", "### One one", "", "#### One one one", "",
    "##### Deep one", "", "##### Deep two", "", "##### Deep three", "", "##### Deep four", "",
    "## Two", "", "### Two one", "",
  ].join("\n");
  const { blocks, model: built } = model(bare);
  const deep = built.sections.find((s) => s.number === "1.1.1.2");
  const nav = SECTIONS.buildScrubberNav(blocks, built, deep.start);
  assert.deepEqual(rowOf(nav, built),
    ["1", "1.1", "1.1.1", "1.1.1.1", "1.1.1.2", "1.1.1.3", "…(1.1.1.4)", "2"]);
  // The title block stands at the first section, and skipped source
  // levels collapse before the frontier ever sees them.
  assert.deepEqual(rowOf(SECTIONS.buildScrubberNav(blocks, built, built.titleBlock), built), ["1", "2"]);
  const skipped = "# T\n\n## Alpha\n\nWords.\n\n##### Deep\n\nWords.\n\n##### Deep two\n\nWords.\n\n## Beta\n\nWords.\n";
  assert.deepEqual(rowReading("1.1", skipped).row, ["1", "1.1", "1.2", "2"]);
  // Author numbers are opaque names by the time the frontier reads
  // them: the tree decides the slice, never the spelling.
  const authored = [
    "# T", "",
    "## III. Third", "", "Words.", "",
    "### A. First", "", "Words.", "", "### B. Second", "", "Words.", "",
    "### C. Third", "", "Words.", "", "### D. Fourth", "", "Words.", "",
    "## IV. Fourth", "", "Words.", "", "### A. First", "", "Words.", "",
  ].join("\n");
  const { blocks: aBlocks, model: aBuilt } = model(authored);
  const second = aBuilt.sections.find((s) => s.title === "Second");
  assert.deepEqual(rowOf(SECTIONS.buildScrubberNav(aBlocks, aBuilt, second.start + 1), aBuilt),
    ["III", "III.A", "III.B", "III.C", "…(III.D)", "IV"]);
});

test("frontier: every block's row keeps document order and one current (`#3397`)", () => {
  const { blocks, model: built } = model(frontierDocument());
  for (let block = 0; block < blocks.length; block += 1) {
    const nav = SECTIONS.buildScrubberNav(blocks, built, block);
    const starts = nav.sections.map((cell) => (cell.kind === "ellipsis"
      ? built.sections[cell.hidden[0]].start
      : cell.start));
    assert.deepEqual(starts, [...starts].sort((a, b) => a - b),
      `the row left document order at block ${block}`);
    assert.equal(new Set(starts).size, starts.length, `a cell repeats at block ${block}`);
    assert.equal(nav.sections.filter((cell) => cell.current).length, 1,
      `not exactly one current at block ${block}`);
    // The top level is always whole, whatever the depth below it.
    assert.deepEqual(
      nav.sections.filter((cell) => cell.kind === "section" && cell.depth === 0).map((c) => c.number),
      ROOTS, `the top level shrank at block ${block}`);
  }
});

test("scrubber: a huge leaf's chunks are all present, one tick a block (`#2266`)", () => {
  const { blocks, model: built } = model(bigDocument());
  const huge = built.sections.find((s) => s.title === "Section 3.2");
  const at = huge.start + 60;
  const nav = SECTIONS.buildScrubberNav(blocks, built, at);
  const range = SECTIONS.sectionChunkRange(built, built.sections.indexOf(huge));
  assert.equal(range.start, huge.start);
  assert.equal(range.end, huge.end);
  assert.ok(range.end - range.start > 100, "the huge leaf holds over a hundred chunks");
  assert.equal(nav.chunks.length, range.end - range.start, "every chunk stands in the row");
  assert.deepEqual(nav.chunks.map((c) => c.block),
    Array.from({ length: range.end - range.start }, (_unused, i) => range.start + i),
    "chunks stay in document order, one a block");
  assert.deepEqual(nav.chunks.filter((c) => c.current).map((c) => c.block), [at],
    "the current chunk is present, once");
  assert.equal(nav.chunks[0].address, "3.2", "the heading chunk addresses as the section");
  assert.equal(nav.chunks[1].address, "3.2 ¶ 1");
});

test("scrubber: a table's chunk lies between the chunks before and after it", () => {
  const markdown = [
    "# Field notes", "",
    "## Results", "",
    "Before the table there is a paragraph with plain words to read aloud.", "",
    "| Lever | Cost |", "| --- | --- |", "| Alpha | 10 |", "| Beta | 20 |", "",
    "After the table there is a paragraph with plain words to read aloud.", "",
  ].join("\n");
  const { blocks, model: built } = model(markdown);
  const tableAt = blocks.findIndex((b) => b.kind === "table");
  assert.ok(tableAt > 0, "the table is one block");
  assert.equal(blocks[tableAt - 1].text.startsWith("Before the table"), true);
  assert.equal(blocks[tableAt + 1].text.startsWith("After the table"), true);
  const nav = SECTIONS.buildScrubberNav(blocks, built, tableAt);
  const place = nav.chunks.findIndex((c) => c.block === tableAt);
  assert.ok(place > 0 && nav.chunks[place].current, "the table chunk is present and current");
  assert.equal(nav.chunks[place - 1].block, tableAt - 1, "the chunk before the table is the paragraph before it");
  assert.equal(nav.chunks[place + 1].block, tableAt + 1, "the chunk after the table is the paragraph after it");
});

test("scrubber: a parent section's own chunks stop at its first subsection", () => {
  const { blocks, model: built } = model(bigDocument());
  const parent = built.sections.find((s) => s.title === "Section 3");
  const range = SECTIONS.sectionChunkRange(built, built.sections.indexOf(parent));
  const firstChild = built.sections[parent.children[0]];
  assert.equal(range.start, parent.start);
  assert.equal(range.end, firstChild.start);
  const nav = SECTIONS.buildScrubberNav(blocks, built, parent.start);
  assert.equal(nav.chunks.length, range.end - range.start);
  for (const cell of nav.chunks) {
    assert.ok(cell.block >= range.start && cell.block < range.end,
      `chunk ${cell.block} inside the parent's own range`);
  }
});

test("scrubber: a document without headings is one Introduction over all its chunks", () => {
  const markdown = Array.from({ length: 80 }, (_, i) => `Paragraph number ${i} carrying enough words to weigh in the balance of the scrubber row.`).join("\n\n");
  const { blocks, model: built } = model(markdown);
  const nav = SECTIONS.buildScrubberNav(blocks, built, 40);
  assert.deepEqual(nav.sections.map((c) => c.number), ["0"], "the lone Introduction is the section row");
  assert.equal(nav.currentSection, 0, "the Introduction holds the position");
  assert.equal(nav.chunks.length, 80, "every chunk stands in the row");
  assert.ok(nav.chunks.some((c) => c.current && c.block === 40));
});

test("scrubber: chunks nest in one group a section, tiling the document (`#2624`)", () => {
  const { blocks, model: built } = model(bigDocument());
  const nav = SECTIONS.buildScrubberNav(blocks, built, 40);
  // One group per section with chunks, in section order, no chunk twice.
  assert.deepEqual(nav.groups.map((g) => g.sectionIndex),
    built.sections.map((s, i) => i).filter((i) => {
      const range = SECTIONS.sectionChunkRange(built, i);
      return range.end > range.start;
    }), "groups are not the sections with chunks, in order");
  const flat = nav.groups.flatMap((g) => g.chunks.map((c) => c.block));
  assert.equal(new Set(flat).size, flat.length, "a chunk stands in two groups");
  assert.deepEqual(flat, [...flat].sort((a, b) => a - b), "grouped chunks leave document order");
  // The current section's flat row is its group's row, unchanged.
  const current = nav.groups.find((g) => g.sectionIndex === nav.currentSection);
  assert.deepEqual(nav.chunks.map((c) => c.block), current.chunks.map((c) => c.block),
    "the current section's chunks differ inside and outside their group");
});
