// Stateless helpers every part of the page can use: text, identifiers and time, with no state and
// no browser. Its public interface. `#624 voice-page-modularity`.

export { MONO_EM, SPACE_EM, WIDE_SCRIPT, glyphEm, monoEm } from "./glyphs.ts";
export { linkKind } from "./links.ts";
export type { LinkKind } from "./links.ts";
export { channelsAlphabetical, searchTermMatches, searchTermRanges, sentenceStart, spokenSentenceLength, withoutTimestampCitations } from "./text.ts";
export {
  MENTION_PICKS_MAX,
  MENTION_POPUP_ROWS,
  convertMentions,
  deconvertMentions,
  mentionCandidatesFrom,
  mentionPicksOf,
  mentionTriggerAt,
  rankMentionCandidates,
} from "./mentions.ts";
export type {
  MentionCandidate,
  MentionCensusEntry,
  MentionConversion,
  MentionPick,
  MentionSourceMessage,
  MentionTrigger,
} from "./mentions.ts";
export { DEEP_LINK_PART_MAX, deepLinkRefFrom, deepLinkRefText, messageLinkRef } from "./refs.ts";
export { readGotoText } from "./gotoref.ts";
export type { GotoReading } from "./gotoref.ts";
export type { DeepLinkRef, MessageLinkRef } from "./refs.ts";
export { createSerialQueue } from "./queue.ts";
export type { SerialQueue } from "./queue.ts";
export {
  ANGLE_LINK,
  BARE_ADDRESS,
  HTTP_ADDRESS,
  HTTP_ADDRESS_AT,
  LINK_NAME_MAX,
  LINK_TARGET_MAX,
  TRAILING,
  WORD_BEFORE,
  addressStartsAt,
  angleLinkAt,
  bareLinkAt,
  linksIn,
  mergeLinks,
  markdownLinkAt,
  trimAddress,
  unwrappedLabel,
} from "./addresses.ts";
export type { FoundLink } from "./addresses.ts";
