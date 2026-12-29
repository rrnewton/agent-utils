// Read-aloud steering math, with no browser or page state (`#624 voice-page-modularity`).
import type { SpeechSegment } from "./pieces.ts";
import type { PreparedBlock } from "./prepared.ts";

export interface ReadTimeline {
  /** When this part's first audio sample is due (a cold start's pre-roll, `#1800`, is before it). */
  startsAt: number | null;
  endsAt: number;
  finished: boolean;
  gaps: readonly (readonly [number, number])[];
  /**
   * `reader-highlight-sync`. When speech itself begins and (as far as it has arrived) ends:
   * the first and last loud samples. A read's audio opens with 0.55-0.8 s of silence in every
   * read measured (`#191`) and closes with more, none of it text. Absent on a player that
   * cannot hear its samples, where the whole audio stands.
   */
  speechStartsAt?: number | null;
  speechEndsAt?: number | null;
  /** Seconds of this part's audio dropped before scheduling (a resume's skip, `#2625`). */
  offset?: number;
  /** Seconds of its SPEECH in that skip, from the dropped samples' own onset. */
  speechOffset?: number;
  /**
   * `#3509 elevenlabs-marker-drift`. The quiet stretches inside the audio
   * actually scheduled, each `[from, to]` on the audio clock: the pauses
   * the voice itself left, head and tail silence included. Absent on a
   * player that cannot hear its samples.
   */
  pauses?: readonly (readonly [number, number])[];
}


/**
 * `#376 read-aloud-blocks`. Where the parts of one read are scheduled on the audio clock: each part
 * begins where the one before it ends, so a block boundary adds no silence when the next block's
 * audio is already there. `playAt` is the context time the next sample is due.
 */
export function readClock() {
  return { playAt: 0 };
}


/**
 * How long a part's audio clock ran with nothing to play before `at`, from its first sample: the
 * underruns, which say nothing. `#472 gate-flake-hardening`: counted as speech, a stall in the
 * middle of a block moved the light on through the silence, then BACK a sentence once the block had
 * arrived whole and its length was the audio's own, gaps and all.
 */
export function silentBefore(timeline: ReadTimeline, at: number) {
  let silent = 0;
  for (const [from, to] of timeline.gaps || []) silent += Math.max(0, Math.min(to, at) - from);
  return silent;
}

/**
 * `reader-highlight-sync`. How much of a part's SPEECH had been said at `now`, how much of it
 * there is, and the share: the sentence light's arithmetic, and the learned speaking rate's.
 * Only the loud stretch counts — the head silence every block opens with, its tail, a cold
 * start's pre-roll and an underrun's gaps are none of them text, and counting them lit the
 * second sentence most of a second before it was said (measured: 0.82 s early on eight
 * one-second sentences behind 0.8 s of head silence, worse at a fast pace, where the silence
 * is a larger share of the block). What a resume skipped counts too (`speechOffset`, `#2625`):
 * the remaining audio is never mapped onto the whole text. `expected` is how long the speech
 * is expected to run (its characters at the learned pace) while it is still arriving; once it
 * has all arrived, its own loud length rules. Nothing past what has arrived has been said:
 * the clock running on into a stall is silence before its gap is known.
 */
export function speechPosition(
  timeline: ReadTimeline,
  now: number,
  expected: number,
): { said: number; length: number; through: number } {
  if (timeline.startsAt === null) return { said: 0, length: 0, through: 0 };
  // A player that hears its samples and has heard no loud one yet: the head silence is
  // still arriving, and nothing beyond a resume's skip has been said.
  if (timeline.speechStartsAt === null) {
    const skipped = timeline.speechOffset || 0;
    const length = Math.max(skipped, expected);
    return { said: skipped, length, through: length > 0 ? Math.min(1, skipped / length) : 0 };
  }
  const clock = speechClock(timeline)!;
  const arrived = clock(timeline.speechEndsAt ?? timeline.endsAt);
  const length = timeline.finished ? arrived : Math.max(arrived, expected);
  const said = Math.min(clock(now), arrived);
  return { said, length, through: length > 0 ? Math.min(1, Math.max(0, said / length)) : 0 };
}

/**
 * An audio-clock instant as seconds of a part's speech, a resume's skip
 * included and underruns out; null where no speech has been heard yet.
 * The one conversion `speechPosition` and the sentence cursor below share,
 * so a pause and the moment judging it cannot stand in two spaces.
 */
function speechClock(timeline: ReadTimeline): ((at: number) => number) | null {
  if (timeline.startsAt === null || timeline.speechStartsAt === null) return null;
  const origin = timeline.speechStartsAt ?? timeline.startsAt;
  const offset = timeline.speechOffset || 0;
  return (at) => offset + Math.max(0, Math.min(at, timeline.endsAt) - origin
    - (silentBefore(timeline, Math.min(at, timeline.endsAt)) - silentBefore(timeline, origin)));
}

/**
 * `#3509 elevenlabs-marker-drift`. The shortest quiet stretch that can be
 * a sentence boundary. Measured with this page's own detector on local
 * Piper speech (ten reader-shaped blocks at 100% and 120%) and on a
 * recorded human reading: this separates word stops from clause pauses,
 * and it does not separate sentences from commas. Piper's word stops ran
 * to 140 ms, its sentence pauses 299-379 ms at both paces, and its comma
 * and colon pauses 150-509 ms; the human's paragraph pauses ran
 * 610-1520 ms with 550 ms of quiet inside one sentence. So a candidate
 * is only evidence to match against the shares, never a boundary by its
 * length alone. ElevenLabs speaks 120% itself, so no server stretch
 * compresses its pauses there; past its own pace the stretch does, and
 * a pause it shrinks under this leaves the boundary on its share.
 */
const SENTENCE_PAUSE_MIN_MS = 150;
/**
 * `#3509`. How far a pause's middle may stand from a boundary's
 * character share and still be that boundary. The measured shares
 * missed the next sentence's onset by -936 to +365 ms — short
 * sentences, drawn numbers the voice spells out, and table labels all
 * cost speech their characters don't say — and every true pause's
 * middle stood inside this, while a wider window only let wrong commas
 * in when a sentence pause was missing. Past it, the share stands.
 */
const SENTENCE_PAUSE_WINDOW_MS = 850;

/**
 * `#3509 elevenlabs-marker-drift`. Which of `lengths`' sentences the
 * audio had reached at `now`, where `lengths` is how many characters
 * each says and `expected` is `speechPosition`'s length while the audio
 * arrives.
 *
 * Character share alone was the old rule, and it assumes a voice says
 * every sentence at one rate and spends its pauses in proportion to the
 * text. At 120% neither holds well enough: the marker ran ahead into
 * pauses the voice was still in, then stood behind a sentence already
 * being heard. There is no boundary event on this wire, but the audio
 * the page scheduled holds the pauses themselves, so each boundary
 * takes the pause the voice left near its share — the boundary is where
 * that pause ENDS, because the next sentence isn't being said until the
 * speech resumes, so the marker moves when the words start rather than
 * when the last ones stop — and keeps the share where no such pause
 * stands. A table row reads the same way, its cells the sentences here,
 * labels and colons included.
 *
 * Boundaries and pauses are matched together rather than one at a time,
 * in order and each pause once, for the least total distance from the
 * shares to the pauses' MIDDLES. A share estimates where the text
 * boundary falls in the whole stretch, pauses included, so it stands
 * inside the pause rather than at either edge: matching the pause's end
 * let a table label's colon steal a measured boundary and put a
 * numbers block's true pause outside the window, and matching its start
 * made the mirror mistake. A greedy pass could spend the next
 * sentence's pause on a boundary a comma happened to stand nearer, and
 * every later boundary would then be judged against what was left.
 * Leaving a boundary on its share costs the whole window, so a pause
 * inside the window always beats no evidence, and one past it is never
 * taken.
 *
 * Everything the position already settled stays settled: only the loud
 * stretch counts, nothing past what has arrived has been said, a
 * resume's skip is part of what was heard (its dropped pauses simply
 * aren't evidence), and a corrected length moves the cursor in either
 * direction rather than holding a stale estimate (`#3238`). The caller
 * reads `now` at the speaker, output latency out.
 */
export function sentenceAtAudioPosition(
  timeline: ReadTimeline,
  now: number,
  expected: number,
  lengths: readonly number[],
): number {
  const total = lengths.reduce((sum, length) => sum + Math.max(0, length), 0);
  if (lengths.length < 2 || total <= 0) return Math.max(0, lengths.length - 1);
  const { said, length } = speechPosition(timeline, now, expected);
  if (!(length > 0) || !Number.isFinite(said)) return 0;
  // Each boundary's character share, in seconds of speech.
  const shares: number[] = [];
  let reached = 0;
  for (const one of lengths.slice(0, -1)) {
    reached += Math.max(0, one);
    shares.push(length * reached / total);
  }
  const clock = speechClock(timeline);
  const arrived = clock === null ? 0 : clock(timeline.speechEndsAt ?? timeline.endsAt);
  // The pauses inside the speech that has arrived, in its own seconds.
  // Head and tail silence clamp to nothing there, and so does a pause
  // the synthesis hasn't resumed from yet, which no boundary may take
  // until the next sentence's speech is actually in hand.
  const pauses = (clock === null ? [] : (timeline.pauses ?? [])
    .map(([from, to]) => [clock(from), Math.min(clock(to), arrived)] as const))
    .filter(([from, to]) => to - from >= SENTENCE_PAUSE_MIN_MS / 1000)
    .sort((one, other) => one[1] - other[1]);
  const reach = SENTENCE_PAUSE_WINDOW_MS / 1000;
  // Least cost for the first `i` boundaries over the first `j` pauses,
  // with the choice that reached it: a share, a pause taken, a pause left.
  const cost: number[][] = [pauses.map(() => 0).concat(0)];
  const choice: string[][] = [pauses.map(() => "left").concat("")];
  for (let i = 1; i <= shares.length; i += 1) {
    cost.push([i * reach]);
    choice.push(["share"]);
    for (let j = 1; j <= pauses.length; j += 1) {
      const pause = pauses[j - 1]!;
      const away = Math.abs((pause[0] + pause[1]) / 2 - shares[i - 1]!);
      const routes: [number, string][] = [
        [cost[i - 1]![j]! + reach, "share"],
        [cost[i]![j - 1]!, "left"],
        ...(away <= reach ? [[cost[i - 1]![j - 1]! + away, "pause"] as [number, string]] : []),
      ];
      const best = routes.reduce((one, other) => other[0] < one[0] ? other : one);
      cost[i]!.push(best[0]);
      choice[i]!.push(best[1]);
    }
  }
  const evidenced: (number | null)[] = shares.map(() => null);
  for (let i = shares.length, j = pauses.length; i > 0; ) {
    const took = choice[i]![j]!;
    if (took === "pause") {
      evidenced[i - 1] = pauses[j - 1]![1];
      i -= 1;
      j -= 1;
    } else if (took === "left" && j > 0) {
      j -= 1;
    } else {
      i -= 1;
    }
  }
  // A boundary on evidence can pass the share left beside it, and a
  // plain forward clamp then gave that sentence no time at all, so the
  // light skipped it however long the voice spent on it. A run of shares
  // that no longer fits between the evidenced boundaries around it —
  // the block's own edges where there are none — is spread between them
  // in its shares' own proportions instead. A run that still fits keeps
  // its shares exactly, because one wrong anchor shouldn't move every
  // boundary beside it.
  const boundaries = [...shares];
  for (let from = 0; from < shares.length; ) {
    if (evidenced[from] !== null) {
      boundaries[from] = evidenced[from]!;
      from += 1;
      continue;
    }
    let to = from;
    while (to < shares.length && evidenced[to] === null) to += 1;
    const lowShare = from === 0 ? 0 : shares[from - 1]!;
    const low = from === 0 ? 0 : evidenced[from - 1]!;
    const highShare = to === shares.length ? length : shares[to]!;
    const high = to === shares.length ? length : evidenced[to]!;
    if (shares[from]! <= low || shares[to - 1]! >= high) {
      for (let i = from; i < to; i += 1) {
        boundaries[i] = highShare === lowShare ? low
          : low + (shares[i]! - lowShare) * (high - low) / (highShare - lowShare);
      }
    }
    from = to;
  }
  const at = boundaries.findIndex((boundary) => boundary > said);
  return at === -1 ? lengths.length - 1 : at;
}


/**
 * `read-chunk-balance`. How wide each block of the timeline is, from how long each says (`chars`): by
 * the square root, and none over twice the mean, so a long block reads as longer without taking the
 * line. The owner, 2026-10-27: one block must not take most of the width. Rounded to thousandths.
 *
 * @param {number[]} chars
 * @returns {number[]}
 */
export function readTimelineWeights(chars: number[]) {
  const roots = chars.map((count) => Math.sqrt(Math.max(1, count)));
  const mean = roots.reduce((sum, root) => sum + root, 0) / Math.max(1, roots.length);
  return roots.map((root) => Math.round(Math.min(root, 2 * mean) * 1000) / 1000);
}


/**
 * `#627 scrubber-thumb-arrows`. Where each SECTION of a read begins, as indices into its segments, in
 * order, the first always 0: the owner's "big jumps between chapters", beside the blocks' small ones.
 *
 * A section is a message of the row, or a heading of one and what follows it up to the next. A read
 * with neither (one message, no headings: most of them) would leave the fat arrows nothing to do, so
 * there the section is the message's next level down: a drawn block whole, its pieces
 * (`#486 read-aloud-pieces`) together and a run of list items together. Only the kinds and pieces the
 * blocks were prepared as are read, so a row scrolled away or drawn again steers the same.
 *
 * @param {{segments: Array<{part: number, block: number | null}>, blocks?: Array<Array<{kind?: string, piece?: number}> | null> | null}} playing
 * @returns {number[]}
 */
export function readSectionStarts(playing: { segments: readonly SpeechSegment[]; blocks?: (readonly PreparedBlock[] | null)[] | null }) {
  const { segments } = playing;
  const listedOf = (segment: SpeechSegment) => (segment.block === null ? null
    : (playing.blocks! && playing.blocks![segment.part]! && playing.blocks![segment.part]![segment.block!]!) || null);
  const continues = (listed: PreparedBlock | null) => listed !== null && Number.isInteger(listed.piece) && Number(listed.piece) > 0;
  const startsWhere = (begins: (listed: PreparedBlock | null, before: PreparedBlock | null, segment: SpeechSegment, previous: SpeechSegment) => boolean) => segments.flatMap((segment, index) =>
    (index === 0 || begins(listedOf(segment), listedOf(segments[index - 1]!), segment, segments[index - 1]!) ? [index] : []));
  const chapters = startsWhere((listed, _before, segment, previous) => segment.part !== previous.part
    || listed === null || (listed.kind === "heading" && !continues(listed)));
  if (chapters.length > 1) return chapters;
  return startsWhere((listed, before) => listed === null
    || (!continues(listed) && !(listed.kind === "item" && before !== null && before.kind === "item")));
}


/**
 * `#2624 vibe-talk-nested-chunk-navigator`. The group containing segment
 * `at`: the index into `starts` of the last start at or before it, or -1
 * where `starts` is empty or `at` precedes the first start. Pure over the
 * starts `readSectionStarts` (or a document's section tree) already gives.
 */
export function readGroupIndex(starts: readonly number[], at: number): number {
  let group = -1;
  for (let index = 0; index < starts.length; index += 1) {
    if ((starts[index] as number) <= at) group = index;
  }
  return group;
}

/**
 * `#2624 vibe-talk-nested-chunk-navigator`. Where a big-arrow press lands:
 * the first small chunk of the next group (`delta > 0`) or of the previous
 * group (`delta < 0`), as a segment index, or -1 at the last or first group
 * (the press then asks for nothing and its arrow stands disabled). This
 * replaces the `#627 scrubber-thumb-arrows` rule as revised by `#2266`,
 * where big Previous went to the current group's start first and only a
 * second press left the group: big arrows now always change group.
 */
export function readGroupTarget(starts: readonly number[], at: number, delta: number): number {
  if (delta > 0) {
    for (const start of starts) if (start > at) return start;
    return -1;
  }
  const group = readGroupIndex(starts, at);
  if (group <= 0) return -1;
  return starts[group - 1] as number;
}

/**
 * `#2266 vibe-talk-doc-reader-navigator-campaign`. One drawn block's prepared
 * pieces together: consecutive listed blocks sharing one server `element`
 * (a table's rows, a long block's sentence pieces). A server from before
 * pieces lists one block per drawn block with no `element`; each is then its
 * own group, in order.
 */
export interface DocumentBlockGroup {
  readonly kind: string;
  readonly element: number | null;
  readonly members: number[];
}

/** The element groups of one prepared list, in order (see above). */
export function documentBlockGroups(listed: readonly PreparedBlock[]): DocumentBlockGroup[] {
  const groups: DocumentBlockGroup[] = [];
  listed.forEach((block, index) => {
    const element = block && Number.isInteger(block.element) ? block.element as number : null;
    const last = groups[groups.length - 1];
    if (last && element !== null && last.element === element) last.members.push(index);
    else groups.push({ kind: String(block && block.kind || ""), element, members: [index] });
  });
  return groups;
}

/**
 * Whether `groups` align onto a caller's block model: one group a model
 * block, kinds agreeing in order. No model (`kinds` absent or empty) never
 * aligns; callers then keep the prepared list's own numbering.
 */
export function documentGroupsAlign(groups: readonly DocumentBlockGroup[], kinds: readonly string[] | undefined): boolean {
  return !!kinds && kinds.length > 0 && groups.length === kinds.length
    && groups.every((group, at) => group.kind === kinds[at]);
}

function drawnElementOf(listed: readonly PreparedBlock[], listedIndex: number): number {
  const block = listed[listedIndex];
  return block && Number.isInteger(block.element) ? block.element as number : listedIndex;
}

/**
 * The caller's block-model index of prepared block `listedIndex`: its group
 * ordinal where the cuts align, else the server's drawn element (the
 * `#2004` fallback light), else the listed index itself where the caller
 * cut no model. The one mapping position reports use.
 */
export function documentModelBlockForListed(
    listed: readonly PreparedBlock[], kinds: readonly string[] | undefined, listedIndex: number): number {
  if (!kinds || kinds.length === 0) return listedIndex;
  const groups = documentBlockGroups(listed);
  if (documentGroupsAlign(groups, kinds)) {
    const at = groups.findIndex((group) => group.members.includes(listedIndex));
    if (at !== -1) return at;
  }
  return drawnElementOf(listed, listedIndex);
}

/** The above with the piece's place in its block: `{block, piece}` in model space. */
export function documentModelPieceForListed(
    listed: readonly PreparedBlock[], kinds: readonly string[] | undefined, listedIndex: number): { block: number; piece: number } {
  if (!kinds || kinds.length === 0) return { block: listedIndex, piece: 0 };
  const groups = documentBlockGroups(listed);
  const at = groups.findIndex((group) => group.members.includes(listedIndex));
  if (at === -1) return { block: drawnElementOf(listed, listedIndex), piece: 0 };
  const piece = Math.max(0, groups[at]!.members.indexOf(listedIndex));
  return documentGroupsAlign(groups, kinds)
    ? { block: at, piece }
    : { block: drawnElementOf(listed, listedIndex), piece };
}

/**
 * The prepared block a seek to model block `modelBlock` (its `piece`-th
 * piece, clamped) starts at, or -1 where the list is empty: the group's
 * member where the cuts align; else the group the server drew as that
 * block (nearest at or before it); with no model, the listed index itself,
 * clamped, as before a model was cut. Seeking in the page's block space is
 * the inverse of {@link documentModelBlockForListed}; nothing outside the
 * read owner ever names a listed index for a document.
 */
export function documentListedBlockForModel(
    listed: readonly PreparedBlock[], kinds: readonly string[] | undefined,
    modelBlock: number, piece = 0): number {
  if (listed.length === 0) return -1;
  const clamp = (value: number, last: number) => Math.max(0, Math.min(last, Math.floor(value) || 0));
  if (!kinds || kinds.length === 0) return clamp(modelBlock, listed.length - 1);
  const groups = documentBlockGroups(listed);
  let group: DocumentBlockGroup | undefined;
  if (documentGroupsAlign(groups, kinds)) {
    group = groups[clamp(modelBlock, groups.length - 1)];
  } else {
    for (const candidate of groups) {
      const drawn = candidate.element ?? groups.indexOf(candidate);
      if (drawn <= modelBlock) group = candidate;
      if (drawn === modelBlock) break;
      if (drawn > modelBlock && group) break;
    }
    group = group ?? groups[0];
  }
  if (!group || group.members.length === 0) return -1;
  return group.members[clamp(piece, group.members.length - 1)]!;
}
