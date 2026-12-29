// What a read plays and the pieces a block is read in (`#376 read-aloud-blocks`, `#486
// read-aloud-pieces`, `read-chunk-balance`): the page's half of src/render.rs `read_pieces`. Its
// public interface. `#624 voice-page-modularity`.

export { balanceSentences, pieceSkewPasses, readPieces, sentenceEnds, speechSegments } from "./pieces.ts";
export { createPreparedSpeech, ticketLeftMs } from "./prepared.ts";
export type { PreparedBlock, PreparedEntry, PreparedSpeech, PreparedSpeechDependencies, SpeechMoment } from "./prepared.ts";
export { BLOCK_READ_TICKET_MARGIN_MS, READ_RECOVERY_WAITS_MS, isRecoverableReadFailure, recoveryWait, ticketEnded, ticketTooShortForBlocks } from "./recovery.ts";
export {
  BROWSER_SPEECH_CHUNK_CHARS,
  BROWSER_SPEECH_SENTENCE_MIN_CHARS,
  browserSpeechChunks,
  downsampleTo,
  floatToPcm16,
  joinBytes,
  speechElapsedMs,
  wavLayout,
} from "./audio.ts";
export { SPEECH_HOLD_CAP_MS_DEFAULT, SPEECH_HOLD_DBFS_DEFAULT, bufferDbfs, speechHoldFrom } from "./hold.ts";
export type { SpeechHold } from "./hold.ts";

export { documentBlockGroups, documentGroupsAlign, documentListedBlockForModel, documentModelBlockForListed, documentModelPieceForListed, readClock, readGroupIndex, readGroupTarget, readSectionStarts, readTimelineWeights, silentBefore, speechPosition } from "./read-steering.ts";
export type { DocumentBlockGroup } from "./read-steering.ts";

export { DEFAULT_READ_PREROLL_MS, chunkStartSilenceMs, silenceFrameCount } from "./preroll.ts";
export { outputRateFrom } from "./format.ts";
export { recoveryMayRetry } from "./restored-turns.ts";
export { READER_PLACE_KEY, READER_PLACE_MAX_AGE_MS, createBlockAskLedger, dueSegment, heardMsAtPace, heardPosition, isGestureReason, readerContentDigest, readerPlaceEdited, readerPlaceFresh, readerPlaceOf, readerVoiceStands } from "./resume.ts";
export type { ReadReason, ReaderPlaceRecord } from "./resume.ts";
export { createReaderIntent, resyncThrough } from "./intent.ts";
export type { ReadIntent, ReaderIntent } from "./intent.ts";
