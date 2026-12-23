// The Documents navigator's section model (`#1508
// documents-scrubber-multilevel` for the tree and numbers, `#1541
// documents-nav-outline-tree` for the scrubber rows over it): the
// normalized section tree over the ONE block model (`blocks.ts`,
// `#1505`), its numbers, and the two scrubber rows the tree unfolds
// into. Pure over the blocks, so numbering, the you-are-here
// unfolding and its windowing are testable without a reader; the
// reader and the navigator both consume this model, so a tap on a
// cell starts reading at that cell's block and the reading light
// follows in the same index space.
//
// The numbering rules are the approved design's
// (`ai_docs/plans/2026-10-26-documents-view`, "Section numbers"):
// - the title (the document's only heading at its top level, opening it) is
//   not numbered, and its level is dropped from the numbering;
// - depth is the rank among a heading's ancestors, so skipped source levels
//   collapse (`##` then `####` gives `3` and `3.1`, never `3.0.1`);
// - text before the first numbered section is section 0, "Introduction";
// - the author's numbers win, per level: when every heading at a depth
//   already starts with a number or letter (`3.`, `3.2`, `III.`, `A.`), those
//   are the labels and no computed numbering appears beside them.

import type { DocumentReadBlock } from "./blocks.ts";

/** One numbered section of the document, in document order. */
export interface DocumentSection {
  /** The shown number: `0` (Introduction), `1`, `3.2`, or the author's own. */
  number: string;
  /** The heading's words, without any number; "Introduction" for section 0. */
  title: string;
  /** Depth in the normalized tree (0 = top level); the title is excluded. */
  depth: number;
  /** First block of the section (its heading, or 0 for the Introduction). */
  start: number;
  /** One past the section's last block. */
  end: number;
  /** Index of the heading block, or null for the Introduction. */
  headingBlock: number | null;
  /** Index of the parent section in the same list, or -1 at the top level. */
  parent: number;
  /** Indices of the child sections, in order. */
  children: number[];
}

/** The section tree over one document's blocks. */
export interface SectionModel {
  sections: DocumentSection[];
  /** Block index of the title heading, or -1 where the document has none. */
  titleBlock: number;
  /** The section containing each block (the title block maps to -1). */
  sectionOfBlock: number[];
}

const ROMAN_VALUES: Readonly<Record<string, number>> = {
  I: 1, V: 5, X: 10, L: 50, C: 100, D: 500, M: 1000,
};

function romanValue(token: string): number {
  let total = 0;
  let previous = 0;
  for (let at = token.length - 1; at >= 0; at -= 1) {
    const value = ROMAN_VALUES[token.charAt(at)] ?? 0;
    total += value < previous ? -value : value;
    previous = Math.max(previous, value);
  }
  return total;
}

/**
 * The author's own number opening a heading's text, or null where the
 * heading does not start with one: dotted arabic (`3.`, `3.2`, `3.2.`),
 * roman (`III.`, `IV)`), or a single letter (`A.`, `B)`). A bare year or a
 * numbered list item's count is not a section number: the token must end in
 * `.` or `)` or be dotted, and a roman token must be a valid numeral.
 */
export function authorNumberOf(text: string): string | null {
  const trimmed = text.trim();
  const arabic = /^(\d+(?:\.\d+)*)[.)]\s/.exec(trimmed) ?? /^(\d+\.\d+)\s/.exec(trimmed);
  if (arabic !== null) return (arabic[1] ?? "").replace(/\.$/, "");
  const roman = /^([IVXLCDM]{1,7})[.)]\s/.exec(trimmed);
  if (roman !== null) {
    const token = roman[1] ?? "";
    // Valid numerals only: recompose and compare, so `IIII` or `IC` lose.
    const letters = ["M", "CM", "D", "CD", "C", "XC", "L", "XL", "X", "IX", "V", "IV", "I"];
    const values = [1000, 900, 500, 400, 100, 90, 50, 40, 10, 9, 5, 4, 1];
    let rest = romanValue(token);
    let composed = "";
    for (let at = 0; at < values.length; at += 1) {
      while (rest >= (values[at] as number)) {
        composed += letters[at] as string;
        rest -= values[at] as number;
      }
    }
    if (composed === token) return token;
    return null;
  }
  const letter = /^([A-Za-z])[.)]\s/.exec(trimmed);
  if (letter !== null) return (letter[1] ?? "").toUpperCase();
  return null;
}

/**
 * A heading's words without its author's opening number (`#2266`): the
 * title a section cell shows beside its § number, so an authored
 * `3.2 Deep` never reads "3.2 3.2 Deep". Unnumbered headings keep
 * their words whole.
 */
export function bareHeadingTitle(text: string): string {
  const trimmed = text.trim();
  if (authorNumberOf(trimmed) === null) return trimmed;
  return trimmed.replace(/^\S+\s+/, "").trim();
}

/** Build the section model over `blocks` (the read model's own blocks). */
export function buildSections(blocks: readonly DocumentReadBlock[]): SectionModel {
  const headings: Array<{ block: number; level: number; text: string }> = [];
  blocks.forEach((block, at) => {
    if (block.kind === "heading") headings.push({ block: at, level: block.level ?? 1, text: block.text });
  });
  // The title: the first heading, the only one at the shallowest level.
  let titleBlock = -1;
  if (headings.length > 0) {
    const shallowest = Math.min(...headings.map((heading) => heading.level));
    const atShallowest = headings.filter((heading) => heading.level === shallowest);
    if (atShallowest.length === 1 && (atShallowest[0] as (typeof headings)[number]).block === (headings[0] as (typeof headings)[number]).block) {
      titleBlock = (headings[0] as (typeof headings)[number]).block;
    }
  }
  const numbered = headings.filter((heading) => heading.block !== titleBlock);
  // Depth and parent from the ancestor rank, skipping the title entirely.
  interface Placed {
    block: number;
    text: string;
    depth: number;
    parentBlock: number;
    sibling: number;
    author: string | null;
  }
  const placed: Placed[] = [];
  const stack: Array<{ level: number; block: number; siblings: number }> = [];
  for (const heading of numbered) {
    while (stack.length > 0 && (stack[stack.length - 1] as (typeof stack)[number]).level >= heading.level) stack.pop();
    const parent = stack.length > 0 ? (stack[stack.length - 1] as (typeof stack)[number]) : null;
    const depth = stack.length;
    // Sibling count lives on the parent's stack entry (or a root counter).
    let sibling: number;
    if (parent !== null) {
      parent.siblings += 1;
      sibling = parent.siblings;
    } else {
      sibling = placed.filter((entry) => entry.depth === 0).length + 1;
    }
    placed.push({
      block: heading.block,
      text: heading.text,
      depth,
      parentBlock: parent?.block ?? -1,
      sibling,
      author: authorNumberOf(heading.text),
    });
    stack.push({ level: heading.level, block: heading.block, siblings: 0 });
  }
  // The author's numbers win per depth: every heading there must carry one.
  const authorWon = new Map<number, boolean>();
  for (const entry of placed) {
    authorWon.set(entry.depth, (authorWon.get(entry.depth) ?? true) && entry.author !== null);
  }
  const labelOf = new Map<number, string>();
  for (const entry of placed) {
    let segment: string;
    if (authorWon.get(entry.depth) === true && entry.author !== null) {
      const token = entry.author;
      // A full dotted token (`3.2` at depth 1) already names the whole path.
      segment = token.split(".").length === entry.depth + 1 ? token : (token.split(".").pop() as string);
      if (token.split(".").length === entry.depth + 1) {
        labelOf.set(entry.block, token);
        continue;
      }
    } else {
      segment = String(entry.sibling);
    }
    const parentLabel = entry.parentBlock === -1 ? "" : (labelOf.get(entry.parentBlock) ?? "");
    labelOf.set(entry.block, parentLabel === "" ? segment : `${parentLabel}.${segment}`);
  }
  const sections: DocumentSection[] = [];
  const indexOfBlock = new Map<number, number>();
  const firstNumbered = numbered.length > 0 ? (numbered[0] as (typeof numbered)[number]).block : blocks.length;
  const hasIntro = firstNumbered > 0 && blocks.slice(0, firstNumbered).some((_block, at) => at !== titleBlock);
  if (hasIntro) {
    sections.push({
      number: "0", title: "Introduction", depth: 0, start: 0, end: firstNumbered,
      headingBlock: null, parent: -1, children: [],
    });
  }
  placed.forEach((entry, at) => {
    indexOfBlock.set(entry.block, sections.length);
    // A section's span runs to the next heading at its depth or shallower
    // (its descendants lie inside it), or to the document's end.
    let end = blocks.length;
    for (let later = at + 1; later < placed.length; later += 1) {
      if ((placed[later] as (typeof placed)[number]).depth <= entry.depth) {
        end = (placed[later] as (typeof placed)[number]).block;
        break;
      }
    }
    sections.push({
      number: labelOf.get(entry.block) ?? String(entry.sibling),
      // `#2266`: beside the winning author number only the bare words
      // show; a number that did not win its depth stays part of the title.
      title: authorWon.get(entry.depth) === true && entry.author !== null
        ? bareHeadingTitle(entry.text)
        : entry.text,
      depth: entry.depth,
      start: entry.block,
      end,
      headingBlock: entry.block,
      parent: -1,
      children: [],
    });
  });
  // Parents and children by heading block. Top-level sections stay the
  // Introduction's siblings (parent -1), never its children.
  for (const entry of placed) {
    if (entry.parentBlock === -1) continue;
    const child = sections[indexOfBlock.get(entry.block) as number] as DocumentSection;
    const parent = sections[indexOfBlock.get(entry.parentBlock) as number] as DocumentSection;
    child.parent = indexOfBlock.get(entry.parentBlock) as number;
    parent.children.push(indexOfBlock.get(entry.block) as number);
  }
  const sectionOfBlock: number[] = new Array(blocks.length).fill(-1);
  sections.forEach((section, index) => {
    for (let at = section.start; at < section.end; at += 1) sectionOfBlock[at] = index;
  });
  if (titleBlock >= 0) sectionOfBlock[titleBlock] = -1;
  return { sections, titleBlock, sectionOfBlock };
}

/** The section containing block `at`, or -1 (the title block, empty doc). */
export function sectionIndexAt(model: SectionModel, at: number): number {
  if (at < 0 || at >= model.sectionOfBlock.length) return -1;
  return model.sectionOfBlock[at] as number;
}

/**
 * A block's spoken address: `3.2 ¶ 4` (the Introduction is `0 ¶ n`).
 * `#2266`: a section's heading block addresses as the section itself
 * (`3.2`, no paragraph number), so it never shares `¶ 1` with the
 * first body block after it.
 */
export function blockAddress(model: SectionModel, at: number): string {
  const index = sectionIndexAt(model, at);
  if (index === -1) return "";
  const section = model.sections[index] as DocumentSection;
  if (at === section.headingBlock) return section.number;
  let offset = at - section.start + 1;
  if (section.headingBlock !== null && at > section.headingBlock) offset -= 1;
  if (model.titleBlock >= section.start && model.titleBlock < at) offset -= 1;
  return `${section.number} ¶ ${Math.max(1, offset)}`;
}

// The scrubber navigator over the section tree (`#1541
// documents-nav-outline-tree`, revised by `#2266
// vibe-talk-doc-reader-navigator-campaign` and again by `#3397
// frontier-top-row`): two rows that live in the read scrubber, built
// from the section tree rather than from raw block indices. Row one is
// a varying-depth slice through the tree at the reading position (see
// `frontierRow`); row two is the current section's own chunks, one
// chunk exactly one block, every chunk present as an unnumbered tick.
// Reading order is the block model's document order throughout, so a
// table's chunk sits between the chunks before and after it by
// construction.

/** One real section of the top row, in document order. */
export interface ScrubSectionCell {
  kind: "section";
  /** Index into `SectionModel.sections`. */
  sectionIndex: number;
  number: string;
  title: string;
  /** First block of the section: the tap target. */
  start: number;
  depth: number;
  /** The section holding the reading position. */
  current: boolean;
  /** Wholly before the reading position. */
  heard: boolean;
}

/**
 * One hidden run of siblings (`#3397`): the ellipsis beyond the shown
 * neighbours, a real press target rather than decoration.
 */
export interface ScrubEllipsisCell {
  kind: "ellipsis";
  /** The hidden sections, indices into `SectionModel.sections`, in order. */
  hidden: number[];
  /** The hidden section nearest the window: where a press reads from. */
  target: number;
  /** First block of `target`: the tap target. */
  start: number;
  depth: number;
  current: false;
  /** Wholly before the reading position. */
  heard: boolean;
}

/** One cell of the top row. */
export type ScrubSectionRowCell = ScrubSectionCell | ScrubEllipsisCell;

/** One cell of the chunk row: exactly one block, drawn as a tick. */
export interface ScrubChunkCell {
  /** The block this chunk is: the tap target. */
  block: number;
  weight: number;
  current: boolean;
  heard: boolean;
  /** Spoken address of the block (`3.2 ¶ 4`), for its label. */
  address: string;
}

/** One big group of the chunk row: one section's own chunks (`#2624`). */
export interface ScrubChunkGroup {
  /** Index into `SectionModel.sections`. */
  sectionIndex: number;
  /** The section's own chunks, in document order. */
  chunks: ScrubChunkCell[];
}

/** The scrubber's two rows at one reading position. */
export interface ScrubberNavModel {
  /** Row one: the frontier slice (`#3397`), in document order. */
  sections: ScrubSectionRowCell[];
  /** Row two: the current section's own chunks, every one present. */
  chunks: ScrubChunkCell[];
  /**
   * `#2624 vibe-talk-nested-chunk-navigator`: row two nested — every
   * section's own chunks in document order, one group a section, so the
   * row can draw a thin outline around each big group of small chunks.
   * The deepest sections' ranges tile the document (a parent's own
   * chunks end at its first subsection), so no chunk appears twice.
   */
  groups: ScrubChunkGroup[];
  /** Section holding the reading position, or -1 with no sections. */
  currentSection: number;
  /** Where the reading position sits: `3.2 ¶ 4`. */
  address: string;
}

/**
 * A section's own chunks as a block range: from its first block to its
 * first subsection (a leaf's chunks are all its blocks). The ranges of
 * the deepest sections tile the document in order, title apart.
 */
export function sectionChunkRange(
  model: SectionModel,
  sectionIndex: number,
): { start: number; end: number } {
  const section = model.sections[sectionIndex] as DocumentSection;
  const firstChild = section.children[0];
  return {
    start: section.start,
    end: firstChild === undefined
      ? section.end
      : (model.sections[firstChild] as DocumentSection).start,
  };
}

/**
 * The frontier's window policy (`#3397`), in one place: how many
 * siblings stand beside the section on the path at each expanded level
 * below the top. The top level itself never windows — many top-level
 * sections simply scroll off either edge of the row.
 */
const FRONTIER_NEIGHBOURS = 1;

/** One entry of a windowed sibling list: a shown section, or a hidden run. */
type FrontierEntry =
  | { shown: number }
  | { hidden: number[]; target: number };

/**
 * Window one sibling list around the section on the path (`pathAt` is
 * its place in `siblings`): that section with `FRONTIER_NEIGHBOURS`
 * neighbours on each side, and one hidden run for whatever lies beyond
 * on a side, however much that is. A run's target is the hidden section
 * nearest the window, so pressing outward steps the window along
 * instead of jumping to the far end. The two sides are the same rule
 * read in opposite directions, which is what makes the backwards side
 * mirror the forwards one.
 */
function frontierWindow(siblings: readonly number[], pathAt: number): FrontierEntry[] {
  const first = Math.max(0, pathAt - FRONTIER_NEIGHBOURS);
  const last = Math.min(siblings.length - 1, pathAt + FRONTIER_NEIGHBOURS);
  const entries: FrontierEntry[] = [];
  if (first > 0) {
    const hidden = siblings.slice(0, first);
    entries.push({ hidden, target: hidden[hidden.length - 1] as number });
  }
  for (let at = first; at <= last; at += 1) entries.push({ shown: siblings[at] as number });
  if (last < siblings.length - 1) {
    const hidden = siblings.slice(last + 1);
    entries.push({ hidden, target: hidden[0] as number });
  }
  return entries;
}

/**
 * The top row at one reading position (`#3397 frontier-top-row`): a
 * varying-depth slice through the section tree, not the flat list.
 * Every top-level section stands in the row, unexpanded except for the
 * one holding the read, and each ancestor of the current section
 * expands in turn — so reading 13.1.2 shows its neighbours 13.1.1 and
 * 13.1.3, an ellipsis beyond them, the successor aunt 13.2, and then
 * 14 whole, without 14.1 or 14.1.1. Only ancestors expand, which is
 * why pressing 14 starts at its heading with the row still top-level
 * and 14.1, then 14.1.1, enter it as the read reaches them. The row
 * holds no memory: the position alone decides it, in document order.
 */
function frontierRow(
  model: SectionModel,
  currentSection: number,
  currentBlock: number,
): ScrubSectionRowCell[] {
  if (currentSection < 0) return [];
  // The path from the top level down to the current section.
  const path: number[] = [];
  for (let at = currentSection; at !== -1; at = (model.sections[at] as DocumentSection).parent) {
    path.unshift(at);
  }
  const row: ScrubSectionRowCell[] = [];
  const walk = (siblings: readonly number[], level: number): void => {
    const onPath = path[level] as number;
    // `#3397`: the top level stands whole and scrolls; below it, each
    // level windows around its section on the path.
    const entries: FrontierEntry[] = level === 0
      ? siblings.map((shown) => ({ shown }))
      : frontierWindow(siblings, siblings.indexOf(onPath));
    for (const entry of entries) {
      if ("hidden" in entry) {
        const target = model.sections[entry.target] as DocumentSection;
        row.push({
          kind: "ellipsis",
          hidden: entry.hidden,
          target: entry.target,
          start: target.start,
          depth: target.depth,
          current: false,
          // A run stands wholly on one side of the read, so its last
          // section decides whether the read has passed it.
          heard: (model.sections[entry.hidden[entry.hidden.length - 1] as number] as DocumentSection).end
            <= currentBlock,
        });
        continue;
      }
      const section = model.sections[entry.shown] as DocumentSection;
      row.push({
        kind: "section",
        sectionIndex: entry.shown,
        number: section.number,
        title: section.title,
        start: section.start,
        depth: section.depth,
        current: entry.shown === currentSection,
        heard: section.end <= currentBlock,
      });
      // An ancestor expands where it stands; the current section and
      // every section off the path stay whole.
      if (entry.shown === onPath && level + 1 < path.length) walk(section.children, level + 1);
    }
  };
  walk(model.sections.flatMap((section, index) => (section.parent === -1 ? [index] : [])), 0);
  return row;
}

/** Build the scrubber's two rows for reading position `currentBlock`. */
export function buildScrubberNav(
  blocks: readonly DocumentReadBlock[],
  model: SectionModel,
  currentBlock: number,
): ScrubberNavModel {
  const address = blockAddress(model, currentBlock);
  let currentSection = sectionIndexAt(model, currentBlock);
  // A position in no section (the title block) stands at the first
  // section, as the reader opens there.
  if (currentSection < 0 && model.sections.length > 0) currentSection = 0;

  const sections = frontierRow(model, currentSection, currentBlock);

  const chunkRange = currentSection >= 0
    ? sectionChunkRange(model, currentSection)
    : { start: 0, end: blocks.length };
  const cellOf = (block: number): ScrubChunkCell => ({
    block,
    weight: Math.max(1, (blocks[block] as DocumentReadBlock).text.length),
    current: block === currentBlock,
    heard: block < currentBlock,
    address: blockAddress(model, block),
  });
  const chunks: ScrubChunkCell[] = [];
  for (let block = chunkRange.start; block < chunkRange.end; block += 1) chunks.push(cellOf(block));
  // `#2624`: every section's own chunks, grouped (see ScrubberNavModel).
  const groups: ScrubChunkGroup[] = model.sections.map((_section, sectionIndex) => {
    const range = sectionChunkRange(model, sectionIndex);
    const cells: ScrubChunkCell[] = [];
    for (let block = range.start; block < range.end; block += 1) cells.push(cellOf(block));
    return { sectionIndex, chunks: cells };
  }).filter((group) => group.chunks.length > 0);
  return { sections, chunks, groups, currentSection, address };
}
