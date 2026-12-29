// Tests for web/src/core/speech/ on its own: the module built as the page build builds it and held
// directly, with no page around it (`#624 voice-page-modularity`). The page's behaviour over the
// same module is tested in ../voice_page.test.mjs.

import { test } from "node:test";
import assert from "node:assert/strict";

import { moduleForTests } from "../../../web/build.mjs";

/** The speech module: what a read plays and how a block is cut (web/src/core/speech). */
const SPEECH_PIECES = await moduleForTests("src/core/speech/index.ts");

test("`#624 voice-page-modularity`: prepared read-aloud tickets end on either clock, from the module alone", () => {
  const { createPreparedSpeech, ticketLeftMs } = SPEECH_PIECES;
  let now = { mono: 100, wall: 5000 };
  const prepared = createPreparedSpeech({ now: () => now });
  const entry = { url: "/speech/a", until: { mono: 200, wall: 5100 }, blocks: null };
  prepared.keep("7", entry);
  assert.deepStrictEqual([prepared.has(7), prepared.size(), prepared.entry(7)], [true, 1, entry], "an id was not read as its string");
  assert.equal(ticketLeftMs(entry, now), 100);
  assert.equal(ticketLeftMs(entry, { mono: 150, wall: 5080 }), 20, "not the nearer of the two deadlines");
  // The phone slept: the monotonic clock stood still while the wall clock, and the ticket, went on.
  now = { mono: 150, wall: 5100 };
  assert.equal(prepared.entry("7"), null, "a ticket past its wall-clock deadline was played");
  assert.equal(prepared.has("7"), false, "an ended ticket was kept");
  prepared.keep("8", { ...entry, until: { mono: 150, wall: 9999 } });
  assert.equal(prepared.entry("8"), null, "a ticket past its monotonic deadline was played");
  // `get` keeps what is past its deadline; `forget` and `clear` drop it.
  prepared.keep("9", entry);
  assert.equal(prepared.get("9"), entry);
  prepared.forget("9");
  assert.equal(prepared.get(9), undefined);
  prepared.keep("10", entry);
  prepared.clear();
  assert.equal(prepared.size(), 0);
});

test("`#2056`: which read-aloud failures a bounded retry may answer, from the module alone", () => {
  const { isRecoverableReadFailure } = SPEECH_PIECES;
  assert.deepStrictEqual(
    ["lost", "malformed", "no_audio"].map((reason) => isRecoverableReadFailure(reason)),
    [true, true, true],
    "a recoverable class would not be retried",
  );
  assert.deepStrictEqual(
    ["silent", "refused", "user_stop", "superseded", "jump", ""].map((reason) => isRecoverableReadFailure(reason)),
    [false, false, false, false, false, false],
    "a non-recoverable class, or no failure at all, would be retried",
  );
});

test("`#624 voice-page-modularity`: when a cut-off read tries again, and when a ticket can no longer carry it, from the module alone", () => {
  const { recoveryWait, ticketEnded, ticketTooShortForBlocks, READ_RECOVERY_WAITS_MS, BLOCK_READ_TICKET_MARGIN_MS } = SPEECH_PIECES;
  assert.deepStrictEqual(READ_RECOVERY_WAITS_MS.map((_, at) => recoveryWait(at)), READ_RECOVERY_WAITS_MS);
  assert.equal(recoveryWait(READ_RECOVERY_WAITS_MS.length), null, "a read tried again after its last try");
  const ticket = { until: { mono: 100, wall: 1000 } };
  assert.deepStrictEqual([ticketEnded(ticket, { mono: 99, wall: 999 }), ticketEnded(ticket, { mono: 100, wall: 0 }), ticketEnded(ticket, { mono: 0, wall: 1000 })],
    [false, true, true]);
  const entry = { url: "/u", until: { mono: BLOCK_READ_TICKET_MARGIN_MS, wall: 10 * BLOCK_READ_TICKET_MARGIN_MS }, blocks: null };
  assert.equal(ticketTooShortForBlocks(entry, { mono: 0, wall: 0 }), false);
  assert.equal(ticketTooShortForBlocks(entry, { mono: 1, wall: 0 }), true, "a ticket with less than the margin left started a read in blocks");
});

test("`read-chunk-balance`: a paragraph's sentences are cut into balanced pieces, as src/render.rs cuts them", () => {
  // The owner's paragraph: sentences of 5, 18, 30 and 8 words, read greedily as 53 and 8. The same
  // examples src/render.rs's `balance_sentences` test holds the server to.
  // The module's own functions (`#624 voice-page-modularity`): the page uses them through readPieces.
  const balance = (counts, alone) => SPEECH_PIECES.balanceSentences(counts, alone);
  const passes = SPEECH_PIECES.pieceSkewPasses;
  assert.equal(passes([53, 8]), false, "the greedy cut passes the balance metric");
  assert.equal(passes([23, 38]), true);
  assert.ok(passes([30, 60]) && !passes([29, 60]));
  assert.deepEqual(balance([5, 18, 30, 8], false), [2, 2]);
  assert.deepEqual(balance([5, 18, 30, 8], true), [2, 2]);
  assert.deepEqual(balance([15, 16, 16], false), [3]);
  assert.deepEqual(balance([15, 16, 16], true), [1, 1, 1]);
  assert.deepEqual(balance([6, 7], true), [2]);
  assert.deepEqual(balance([40, 1, 40], false), [1, 2]);
  assert.deepEqual(balance([60, 1, 60], false), [1, 1, 1]);
  assert.deepEqual(balance([], true), []);
});

test("`#624 voice-page-modularity`: audio as bytes, and a read cut for a device voice, from the module alone", () => {
  const { downsampleTo, floatToPcm16, joinBytes, wavLayout, browserSpeechChunks, BROWSER_SPEECH_CHUNK_CHARS } = SPEECH_PIECES;
  assert.deepStrictEqual([...downsampleTo(new Float32Array([0, 0.5, 1, 0.5]), 4, 2)], [0, 1]);
  assert.deepStrictEqual([...floatToPcm16(new Float32Array([-2, -1, 0, 1, 2]))], [-32768, -32768, 0, 32767, 32767]);
  assert.deepStrictEqual([...joinBytes(new Uint8Array([1]), new Uint8Array([2, 3]))], [1, 2, 3]);
  // A minimal 16-bit PCM WAV header: RIFF, WAVE, a fmt chunk, then data.
  const header = new Uint8Array(44);
  const view = new DataView(header.buffer);
  [..."RIFF"].forEach((c, i) => (header[i] = c.charCodeAt(0)));
  [..."WAVEfmt "].forEach((c, i) => (header[8 + i] = c.charCodeAt(0)));
  view.setUint32(16, 16, true);
  view.setUint16(20, 1, true);
  view.setUint16(22, 1, true);
  view.setUint32(24, 24000, true);
  view.setUint16(34, 16, true);
  [..."data"].forEach((c, i) => (header[36 + i] = c.charCodeAt(0)));
  assert.deepStrictEqual(wavLayout(header), { channels: 1, rate: 24000, dataAt: 44 });
  assert.equal(wavLayout(header.subarray(0, 30)), null, "a header not yet whole was read");
  const long = `${"A sentence that is long enough to stand. ".repeat(10)}`;
  const chunks = browserSpeechChunks(long);
  assert.ok(chunks.length > 1 && chunks.every((chunk) => [...chunk].length <= BROWSER_SPEECH_CHUNK_CHARS));
  assert.equal(chunks.join(" "), long.trim());
});

test("`#1800 vibe-talk-read-aloud-chunk-start-clipping`: a cold chunk start gets the pre-roll, a gapless one gets none", () => {
  const { chunkStartSilenceMs, silenceFrameCount, DEFAULT_READ_PREROLL_MS } = SPEECH_PIECES;
  assert.equal(DEFAULT_READ_PREROLL_MS, 300, "the default pre-roll is not 300 ms");
  assert.equal(chunkStartSilenceMs(true, DEFAULT_READ_PREROLL_MS), 300, "a cold start was given no silence");
  assert.equal(chunkStartSilenceMs(false, DEFAULT_READ_PREROLL_MS), 0, "a gapless start was padded");
  assert.equal(chunkStartSilenceMs(true, 0), 0, "a pre-roll of 0 did not turn the padding off");
  assert.equal(silenceFrameCount(300, 48000), 14400);
  assert.equal(silenceFrameCount(0, 48000), 0);
  assert.equal(silenceFrameCount(300, 1000), 300);
});

test("`#624 voice-page-modularity`: the speech hold reads the server's level and cap, keeps its defaults for anything unusable, and measures a buffer in dBFS", () => {
  const { speechHoldFrom, bufferDbfs, SPEECH_HOLD_DBFS_DEFAULT, SPEECH_HOLD_CAP_MS_DEFAULT } = SPEECH_PIECES;
  const defaults = { levelDbfs: SPEECH_HOLD_DBFS_DEFAULT, capMs: SPEECH_HOLD_CAP_MS_DEFAULT };
  assert.deepStrictEqual({ ...speechHoldFrom(null) }, defaults);
  assert.deepStrictEqual({ ...speechHoldFrom({ level_dbfs: "loud", cap_ms: -1 }) }, defaults);
  assert.deepStrictEqual({ ...speechHoldFrom({ level_dbfs: -30, cap_ms: 0 }) }, { levelDbfs: -30, capMs: 0 }, "a cap of 0 means never wait");
  assert.deepStrictEqual({ ...speechHoldFrom({ level_dbfs: 6, cap_ms: 9e9 }) }, { levelDbfs: 0, capMs: 600000 });
  assert.equal(bufferDbfs(new Float32Array(4)), -Infinity);
  assert.equal(bufferDbfs(new Float32Array(0)), -Infinity);
  assert.equal(bufferDbfs(new Float32Array([1, -1, 1, -1])), 0);
  assert.ok(Math.abs(bufferDbfs(new Float32Array([0.1, -0.1])) + 20) < 1e-5, "a tenth of full scale is -20 dBFS (to float32 precision)");
});

test("`#2266 vibe-talk-doc-reader-navigator-campaign`: model blocks and prepared pieces map by element groups, both ways", () => {
  const { documentBlockGroups, documentGroupsAlign, documentListedBlockForModel,
    documentModelBlockForListed, documentModelPieceForListed } = SPEECH_PIECES;
  // The diagnosis canary in miniature: 9 model blocks; the long paragraph is
  // 2 server pieces and the table is one piece a body row (13 listed).
  const kinds = ["heading", "heading", "paragraph", "table", "heading", "paragraph", "paragraph", "heading", "paragraph"];
  const listed = [];
  const push = (element, kind, pieces) => {
    for (let piece = 0; piece < pieces; piece += 1) listed.push({ kind, element, piece, pieces, spoken: true });
  };
  push(0, "heading", 1); push(1, "heading", 1); push(2, "paragraph", 2); push(3, "table", 4);
  push(4, "heading", 1); push(5, "paragraph", 1); push(6, "paragraph", 1);
  push(7, "heading", 1); push(8, "paragraph", 1);
  assert.equal(listed.length, 13);

  const groups = documentBlockGroups(listed);
  assert.deepStrictEqual(groups.map((group) => group.members.length), [1, 1, 2, 4, 1, 1, 1, 1, 1]);
  assert.equal(documentGroupsAlign(groups, kinds), true, "the canary cuts do not align");

  // Reporting: a listed piece names its model block (table rows are block 3).
  assert.equal(documentModelBlockForListed(listed, kinds, 7), 3, "the last table row is not the table block");
  assert.equal(documentModelBlockForListed(listed, kinds, 8), 4, "the heading after the table is not model block 4");
  assert.equal(documentModelBlockForListed(listed, kinds, 3), 2, "the long paragraph's second piece is not its block");
  assert.deepStrictEqual(documentModelPieceForListed(listed, kinds, 6), { block: 3, piece: 2 });
  assert.deepStrictEqual(documentModelPieceForListed(listed, kinds, 3), { block: 2, piece: 1 });

  // Seeking: a model block (and piece) names its listed piece — the inverse.
  assert.equal(documentListedBlockForModel(listed, kinds, 4), 8, "section after the table sought in listed space");
  assert.equal(documentListedBlockForModel(listed, kinds, 3, 2), 6, "the table's third row was not sought");
  assert.equal(documentListedBlockForModel(listed, kinds, 2, 1), 3);
  assert.equal(documentListedBlockForModel(listed, kinds, 2, 99), 3, "a piece past the block did not clamp inside it");
  assert.equal(documentListedBlockForModel(listed, kinds, 99), 12, "a block past the end did not clamp to the last block");
  assert.equal(documentListedBlockForModel(listed, kinds, -1), 0);
  for (let at = 0; at < listed.length; at += 1) {
    const model = documentModelPieceForListed(listed, kinds, at);
    assert.equal(documentListedBlockForModel(listed, kinds, model.block, model.piece), at,
      `listed ${at} does not round-trip through model space`);
  }

  // Unaligned cuts (a front-matter block only one side counts): fall back to
  // the server's drawn element, never silence and never the top.
  const shifted = ["paragraph", ...kinds];
  assert.equal(documentGroupsAlign(groups, shifted), false);
  assert.equal(documentModelBlockForListed(listed, shifted, 8), 4, "unaligned reporting lost the drawn element");
  assert.equal(documentListedBlockForModel(listed, shifted, 4), 8, "unaligned seeking missed its drawn block");
  assert.equal(documentListedBlockForModel(listed, shifted, 3, 1), 5);

  // No model cut: the prepared list's own numbering, as before.
  assert.equal(documentModelBlockForListed(listed, undefined, 7), 7);
  assert.equal(documentListedBlockForModel(listed, undefined, 7), 7);
  assert.equal(documentListedBlockForModel([], kinds, 0), -1, "an empty list sought somewhere");

  // A pre-pieces server (no `element`): one listed block a drawn block.
  const plain = kinds.map((kind) => ({ kind, spoken: true }));
  assert.equal(documentGroupsAlign(documentBlockGroups(plain), kinds), true);
  assert.equal(documentListedBlockForModel(plain, kinds, 4), 4);
  assert.equal(documentModelBlockForListed(plain, kinds, 4), 4);
});

test("`#2624 vibe-talk-nested-chunk-navigator`: big arrows land on the first chunk of the next or previous group", () => {
  const { readGroupIndex, readGroupTarget } = SPEECH_PIECES;
  const starts = [0, 3, 7];
  // Next: from a group's first chunk, from inside it, and at the last group.
  assert.equal(readGroupTarget(starts, 0, 1), 3);
  assert.equal(readGroupTarget(starts, 2, 1), 3, "next from inside a group skipped its first chunk");
  assert.equal(readGroupTarget(starts, 6, 1), 7);
  assert.equal(readGroupTarget(starts, 7, 1), -1, "next in the last group landed somewhere");
  assert.equal(readGroupTarget(starts, 9, 1), -1);
  // Previous: always the previous group's first, never the current start
  // (the `#627`/`#2266` landing this replaces).
  assert.equal(readGroupTarget(starts, 7, -1), 3);
  assert.equal(readGroupTarget(starts, 5, -1), 0, "previous from inside a group landed on its own start");
  assert.equal(readGroupTarget(starts, 3, -1), 0);
  assert.equal(readGroupTarget(starts, 2, -1), -1, "previous in the first group landed somewhere");
  assert.equal(readGroupTarget(starts, 0, -1), -1);
  // One group: neither direction lands.
  assert.equal(readGroupTarget([0], 0, 1), -1);
  assert.equal(readGroupTarget([0], 4, -1), -1);
  assert.equal(readGroupIndex(starts, 5), 1);
  assert.equal(readGroupIndex([], 0), -1);
});

test("`#2625 vibe-talk-read-aloud-block0-asked-twice`: how much of a part was heard, and whether that was all of it", () => {
  const { heardPosition } = SPEECH_PIECES;
  // Nothing scheduled yet: nothing heard, and not done.
  assert.deepEqual(heardPosition(null, 10, 5000), { heardMs: 0, done: false });
  assert.deepEqual(heardPosition({ startsAt: null, endsAt: 0, finished: false, gaps: [] }, 10, 5000), { heardMs: 0, done: false });
  // Ten seconds arrived (2..12), all of it here: at 7s, five seconds heard, not done.
  const whole = { startsAt: 2, endsAt: 12, finished: true, gaps: [] };
  assert.deepEqual(heardPosition(whole, 7, 10000), { heardMs: 5000, done: false });
  assert.deepEqual(heardPosition(whole, 12, 10000), { heardMs: 10000, done: true });
  assert.deepEqual(heardPosition(whole, 99, 10000), { heardMs: 10000, done: true }, "past the end heard more than there is");
  // An underrun's gap (4..6) is silence, not speech: at 8s, four seconds heard.
  const gapped = { startsAt: 2, endsAt: 12, finished: true, gaps: [[4, 6]] };
  assert.deepEqual(heardPosition(gapped, 8, 8000), { heardMs: 4000, done: false });
  assert.deepEqual(heardPosition(gapped, 12, 8000), { heardMs: 8000, done: true });
  // Still arriving: the expected length rules, so a part is not done early.
  const arriving = { startsAt: 2, endsAt: 7, finished: false, gaps: [] };
  assert.deepEqual(heardPosition(arriving, 7, 10000), { heardMs: 5000, done: false });
  assert.deepEqual(heardPosition(arriving, 7, 4000), { heardMs: 5000, done: true });
});

test("`#2625 vibe-talk-read-aloud-block0-asked-twice`: machinery may ask one ticket for one block only so often without a gesture", () => {
  const { createBlockAskLedger, isGestureReason } = SPEECH_PIECES;
  assert.equal(isGestureReason("tap"), true);
  assert.equal(isGestureReason("jump"), true);
  for (const reason of ["resume", "view-switch", "retry", "autoplay"]) {
    assert.equal(isGestureReason(reason), false, `${reason} counted as a gesture`);
  }
  const ledger = createBlockAskLedger(2);
  // A gesture asks freely and starts the count over.
  assert.equal(ledger.ask("ticket|0", true), true);
  assert.equal(ledger.ask("ticket|0", false), true, "the first machinery ask was refused");
  assert.equal(ledger.ask("ticket|0", false), true, "the second machinery ask was refused");
  assert.equal(ledger.ask("ticket|0", false), false, "machinery asked a third time without a gesture");
  assert.equal(ledger.ask("ticket|0", false), false, "machinery asked a fourth time without a gesture");
  // Another block, and another ticket, keep their own counts.
  assert.equal(ledger.ask("ticket|1", false), true, "one block's cap starved another");
  assert.equal(ledger.ask("other|0", false), true, "one ticket's cap starved another");
  // A fresh gesture on the capped block asks again at once.
  assert.equal(ledger.ask("ticket|0", true), true, "a gesture was capped");
  assert.equal(ledger.ask("ticket|0", false), true, "the count did not start over after a gesture");
});

test("`reader-highlight-sync`: only the loud stretch is text, and a resume counts what it skipped", () => {
  const { heardPosition, speechPosition } = SPEECH_PIECES;
  // 0.8 s of head silence, eight seconds said, 0.2 s of tail: at the first loud
  // sample nothing has been said, halfway through the speech is half the text,
  // and the tail says no more. Counting the audio whole lit sentence two 0.82 s early.
  const silent = { startsAt: 10, endsAt: 19, finished: true, gaps: [], speechStartsAt: 10.8, speechEndsAt: 18.8 };
  assert.deepEqual(speechPosition(silent, 10.8, 99), { said: 0, length: 8, through: 0 });
  assert.equal(speechPosition(silent, 14.8, 99).through, 0.5);
  assert.equal(speechPosition(silent, 19, 99).through, 1);
  // An underrun inside the speech is not speech either.
  const gapped = { ...silent, endsAt: 20, speechEndsAt: 19.8, gaps: [[12, 13]] };
  assert.equal(speechPosition(gapped, 15.8, 99).through, 0.5);
  // Still arriving, the expected speech rules until more than it has arrived.
  const arriving = { startsAt: 0, endsAt: 3, finished: false, gaps: [], speechStartsAt: 0.8, speechEndsAt: 3 };
  assert.ok(Math.abs(speechPosition(arriving, 2.8, 8).through - 0.25) < 1e-9);
  assert.ok(Math.abs(speechPosition(arriving, 99, 8).said - 2.2) < 1e-9, "the clock ran on into a stall");
  // A resume that skipped 4.8 s of audio, four of them speech: the light starts
  // halfway, never at the top, and a second hold hears the whole of it.
  const resumed = { startsAt: 20, endsAt: 24.2, finished: true, gaps: [],
    speechStartsAt: 20, speechEndsAt: 24, offset: 4.8, speechOffset: 4 };
  assert.equal(speechPosition(resumed, 20, 8).through, 0.5);
  assert.equal(speechPosition(resumed, 24, 8).through, 1);
  assert.deepEqual(heardPosition(resumed, 21, 8000), { heardMs: 5800, done: false });
  // No loud samples reported: the whole audio stands, as before.
  assert.equal(speechPosition({ startsAt: 2, endsAt: 12, finished: true, gaps: [] }, 7, 99).through, 0.5);
  assert.deepEqual(speechPosition({ startsAt: null, endsAt: 0, finished: false, gaps: [] }, 7, 8),
    { said: 0, length: 0, through: 0 });
});

test("`#3238`: one intent, held before audio, and stale callbacks do nothing", () => {
  const { createReaderIntent, resyncThrough, speechPosition } = SPEECH_PIECES;
  const intent = createReaderIntent();
  assert.equal(intent.pause(), false, "idle has nothing to hold");
  assert.equal(intent.resume(), false);
  // Loading: a reply holds it before any player exists, twice is still held.
  const loading = intent.begin();
  assert.equal(intent.pause(), true);
  assert.equal(intent.pause(), false);
  assert.equal(intent.held(), true);
  assert.equal(intent.current(loading), false, "a timer armed while loading outlived the pause");
  // The player arrives held; resume plays, and its stale suspend can't act.
  assert.equal(intent.resume(), true);
  const playing = intent.generation();
  assert.equal(intent.current(playing), true);
  intent.pause();
  assert.equal(intent.current(playing), false, "a late announce talked over the pause");
  // Jump and recovery keep the hold; stop and a fresh read clear it.
  assert.equal(intent.held(), true);
  intent.stop();
  assert.equal(intent.state(), "idle");
  intent.begin(true);
  assert.equal(intent.held(), true, "a jump made while held cues up held");
  // The light resyncs both ways: a short estimate ran it ahead, then the
  // arrived audio says less, and it comes back instead of standing still.
  const short = { startsAt: 0, endsAt: 4, finished: false, gaps: [], speechStartsAt: 0, speechEndsAt: 4 };
  const ahead = resyncThrough(speechPosition(short, 3, 4).through);
  const whole = { ...short, endsAt: 12, speechEndsAt: 12, finished: true };
  const corrected = resyncThrough(speechPosition(whole, 3, 4).through);
  assert.ok(corrected < ahead, `the light kept a short estimate: ${ahead} then ${corrected}`);
  assert.equal(resyncThrough(2), 1);
  assert.equal(resyncThrough(-1), 0);
});

test("`#3505 reader-exact-resume`: the audio clock names the block being heard, and a damaged place restores nothing", () => {
  const { dueSegment, readerPlaceOf, READER_PLACE_KEY } = SPEECH_PIECES;
  const at = (startsAt) => ({ startsAt, endsAt: startsAt === null ? 0 : startsAt + 60, finished: true, gaps: [] });
  const timelines = [at(0.5), at(60.5), at(120.5)];
  // Before anything is due, and inside each block: the clock decides, with no timer consulted.
  assert.equal(dueSegment(timelines, 0, 0, 0), 0);
  assert.equal(dueSegment(timelines, 60.4, 0, 0), 0);
  assert.equal(dueSegment(timelines, 70.5, 0, 0), 1, "the clock crossed a boundary the capture didn't see");
  assert.equal(dueSegment(timelines, 999, 0, 0), 2);
  // A sample due isn't a sample heard: the route's latency stands between them.
  assert.equal(dueSegment(timelines, 61, 0.75, 0), 0, "a block counted before it reached the speaker");
  assert.equal(dueSegment(timelines, 61.25, 0.75, 0), 1);
  // A jump's target stands a cushion ahead of the clock, and an unstarted block names nothing.
  assert.equal(dueSegment([undefined, undefined, at(10)], 0, 0, 2), 2);
  assert.equal(dueSegment([at(0), at(null)], 999, 0, 0), 0);
  assert.equal(dueSegment([], 999, 0, 0), 0);

  assert.equal(READER_PLACE_KEY, "vibe-talk.voice.reader-place");
  const kept = { v: 1, identity: "abc", channel: "111", playback: "audio", voice: "audio|wit|Ada",
    pace: 100, digest: "0123abcd", readingMode: true,
    id: "205", parts: ["205", "206"], part: 1, block: 3, chunk: null, sentence: 2,
    heardMs: 4210, heardDone: false, paused: true, at: 1798000000000 };
  assert.deepEqual(readerPlaceOf(JSON.stringify(kept)), kept);
  for (const [why, raw] of [
    ["nothing kept", null], ["damaged", "{no"], ["an older shape", JSON.stringify({ ...kept, v: 2 })],
    ["no credential", JSON.stringify({ ...kept, identity: "" })],
    ["another voice's cut", JSON.stringify({ ...kept, playback: "wit" })],
    ["no exact voice", JSON.stringify({ ...kept, voice: "" })],
    ["a pace of nothing", JSON.stringify({ ...kept, pace: 0 })],
    ["a digest that isn't one", JSON.stringify({ ...kept, digest: "words" })],
    ["a part past the row", JSON.stringify({ ...kept, part: 2 })],
    ["a row that isn't the read", JSON.stringify({ ...kept, parts: ["206"] })],
    ["a negative block", JSON.stringify({ ...kept, block: -1 })],
    ["a fractional sentence", JSON.stringify({ ...kept, sentence: 1.5 })],
    ["a day of heard audio", JSON.stringify({ ...kept, heardMs: 86_400_001 })],
    ["a hold that isn't one", JSON.stringify({ ...kept, paused: "yes" })],
  ]) assert.equal(readerPlaceOf(raw), null, `${why} restored a reader`);
});

test("`#3505 reader-exact-resume`: a kept place expires, heard words scale into a new pace, and an edit changes the digest", () => {
  const { READER_PLACE_MAX_AGE_MS, readerPlaceFresh, heardMsAtPace, readerContentDigest } = SPEECH_PIECES;
  const at = 1798000000000;
  assert.equal(READER_PLACE_MAX_AGE_MS, 2 * 60 * 60 * 1000);
  assert.equal(readerPlaceFresh({ at }, at), true);
  assert.equal(readerPlaceFresh({ at }, at + READER_PLACE_MAX_AGE_MS), true, "the boundary itself went stale");
  assert.equal(readerPlaceFresh({ at }, at + READER_PLACE_MAX_AGE_MS + 1), false, "a place hours old still cued");
  assert.equal(readerPlaceFresh({ at }, at - 60_000), true, "a clock put back a minute lost the reader");
  assert.equal(readerPlaceFresh({ at }, at - 60 * 60 * 1000), false, "a place dated ahead stayed fresh until its date");
  // The words are the fact: ten seconds of them at 100% is five at 200%, and the way back.
  assert.equal(heardMsAtPace(10_000, 100, 200), 5_000);
  assert.equal(heardMsAtPace(5_000, 200, 100), 10_000);
  assert.equal(heardMsAtPace(10_000, 120, 120), 10_000);
  assert.equal(heardMsAtPace(10_000, null, null), 10_000);
  assert.equal(heardMsAtPace(10_000, null, 200), 5_000, "an unchosen pace didn't count as the 100% the box shows");
  assert.equal(heardMsAtPace(0, 100, 200), 0);
  const digest = readerContentDigest(["Alpha.", "Bravo."]);
  assert.match(digest, /^[0-9a-f]{8}$/);
  assert.equal(readerContentDigest(["Alpha.", "Bravo."]), digest);
  assert.notEqual(readerContentDigest(["Alpha.", "Bravo, edited."]), digest, "an edit kept the old indexes");
  assert.notEqual(readerContentDigest(["Alpha.Bravo."]), digest, "a message boundary wasn't a fact");
  assert.equal(readerContentDigest(["Alpha.", null]), null, "words nobody could read were digested anyway");
});

test("`#3505 reader-exact-resume`: missing words count as changed, and a device tail cues under its cloud selection", () => {
  const { readerPlaceEdited, readerVoiceStands, readerPlaceOf, readerContentDigest } = SPEECH_PIECES;
  const digest = readerContentDigest(["Alpha.", "Bravo."]);
  assert.equal(readerPlaceEdited(digest, digest), false);
  assert.equal(readerPlaceEdited(digest, readerContentDigest(["Alpha.", "Bravo, edited."])), true);
  // The deleted later part, and a digest nobody could take at the start: neither is proof
  // the indexes still name the words that were read.
  assert.equal(readerPlaceEdited(digest, null), true, "a deleted part read as unedited");
  assert.equal(readerPlaceEdited(null, digest), true, "words nobody digested were trusted anyway");
  assert.equal(readerPlaceEdited(null, null), true);

  // The exact voice, as before, for every place that names no selection apart from it.
  assert.equal(readerVoiceStands({ voice: "audio|wit|Ada" }, "audio|wit|Ada"), true);
  assert.equal(readerVoiceStands({ voice: "audio|wit|Ada" }, "audio|wit|Bryn"), false);
  assert.equal(readerVoiceStands({ voice: "browser|device|" }, "audio|agent|"), false,
    "a record from before the selection field cued under any cloud voice");
  // A device tail: the device that spoke, or the cloud selection it spoke under, and no
  // other cloud voice. A cloud place never borrows the exception in the other direction.
  const tail = { voice: "browser|device|", selectedVoice: "audio|agent|" };
  assert.equal(readerVoiceStands(tail, "audio|agent|"), true, "the tail waited for a toggle nobody would make");
  assert.equal(readerVoiceStands(tail, "browser|device|"), true);
  assert.equal(readerVoiceStands(tail, "audio|wit|Ada"), false);
  assert.equal(readerVoiceStands({ voice: "audio|agent|", selectedVoice: "browser|device|" }, "browser|device|"), false,
    "cloud milliseconds landed in the device voice's chunks");

  // The selection rides the record, stays optional for one written before it, and a damaged
  // one restores nothing.
  const kept = { v: 1, identity: "abc", channel: "111", playback: "browser", voice: "browser|device|",
    selectedVoice: "audio|agent|", pace: 100, digest, readingMode: true,
    id: "205", parts: ["205"], part: 0, block: null, chunk: 2, sentence: null,
    heardMs: 0, heardDone: false, paused: true, at: 1798000000000 };
  assert.deepEqual(readerPlaceOf(JSON.stringify(kept)), kept);
  const { selectedVoice: _gone, ...older } = kept;
  assert.deepEqual(readerPlaceOf(JSON.stringify(older)), older, "an older record stopped restoring");
  assert.equal(readerPlaceOf(JSON.stringify({ ...kept, selectedVoice: "" })), null);
  assert.equal(readerPlaceOf(JSON.stringify({ ...kept, selectedVoice: 7 })), null);
});
