// One store per channel, and the views projected from it. Its public interface.
// `#624 voice-page-modularity`.

export {
  createChannelStore,
  emptyCanon,
  inTimeOrder,
  inViewOf,
  sameMessage,
  threadOf,
  timeOf,
  viewOfKey,
} from "./canon.ts";
export type { ChannelCanon, ChannelStore, ViewCover } from "./canon.ts";
export { DISCORD_PAGE_LIMIT, OLDER_TRIGGER_PX, createOlderPager } from "./paging.ts";
export type { OlderPager } from "./paging.ts";
export {
  allPageAnswersFor,
  deltaSideState,
  exactCount,
  applyNewestPins,
  foldDeltaIn,
  foldPageIn,
  goneByAbsence,
  heldCopies,
  heldNow,
  mergeIntoCanon,
  pageCopyNewer,
  pageFoldIn,
  refreshFailed,
  removedSince,
  upsertThreadSummary,
} from "./fold.ts";
export type { DeltaFoldDependencies, PageFold, PageFoldDependencies, PageFoldInDependencies } from "./fold.ts";
export { serverVersions } from "./versions.ts";
export type { ServerVersions } from "./versions.ts";
export { coverViewOf, projectionOf } from "./views.ts";
export { restoreCanon, savedTimelineOf } from "./saved.ts";
export { isSystemMessage, isSystemThread, newestNewsId, newsRows, purgeSystem, systemKind, systemThreadIds, withoutSystem } from "./system.ts";
export type { SystemMark } from "./system.ts";
export { applyDiscard, planResidency } from "./residency.ts";
export type { DiscardFacts, DiscardResult, DiscardedSpan, HeldRow, PageBoundary, PinReason, ResidencyBudgetShape, ResidencyInput, ResidencyPlan } from "./residency.ts";
export { MESSAGE_CACHE_CHARS, MESSAGE_CACHE_KEY, MESSAGE_CACHE_ROWS, MESSAGE_CACHE_SCOPES, MESSAGE_CACHE_VERSION, createMessageCache, tokenFingerprint } from "./cache.ts";
export type { CacheEntry, CacheShell, MessageCache, MessageCacheDependencies, MessageCacheEnvelope, SavedPage } from "./cache.ts";
export type { SavedCover, SavedTimeline } from "./saved.ts";
export { allReachesThread, noteReplyGapsIn } from "./replies.ts";
export type { GapPage } from "./replies.ts";
export { createCopyOrder } from "./order.ts";
export type { CopyOrder } from "./order.ts";
export { createRemovals, forgetUnplaced } from "./removals.ts";
export type { Removals } from "./removals.ts";
export { foldLiveIn, mergedEditCopy, namedRecord, tailEditNewer } from "./live.ts";
export type { LiveFoldDependencies } from "./live.ts";
export { answeredThread, newerPage, newerPageSpeaksFor, placeFromPage as placeFromPageIn } from "./placement.ts";
export { emptyTally, exactReplyCount, replyTallyOf, tallyRecord, threadUnreadOf, unseenRepliesIn } from "./tally.ts";
export type { ThreadUnread } from "./tally.ts";
export type { ReplyTally } from "./tally.ts";
export { markDoneIn, settleDoneIn, settleUnknownReplies, unsettleReplies } from "./done.ts";
export type { HeldDoneMark } from "./done.ts";
export { AUTHORS_KEY, BUCKETS, LEGACY_AUTHORS_KEY, SELF_ID_KEY, codingAgentsFrom, createIdentities } from "./identities.ts";
export type { CodingAgents, DescribedAccounts, Identities, IdentitiesDependencies, IdentityReader, SeenAuthor } from "./identities.ts";
export { SUMMARY_IN_FLIGHT, createSummaries, summaryKey } from "./summaries.ts";
export type { HeldSummary, Summaries, SummariesDependencies, SummaryAnswer, SummaryTarget } from "./summaries.ts";
export { createChannelDirectory } from "./directory.ts";
export type { ChannelDirectory, DeploymentCapabilities } from "./directory.ts";
export { answerUnplaced, heldAsSent, unplacedToAsk } from "./unplaced.ts";
export { UNPACK_READS_AT_ONCE, createUnpackReads } from "./unpackreads.ts";
export { isThreadRoot, readLook, unpackHeldMessages, unpackMessages, unpackReadSignature } from "./unpackheld.ts";
export type { UnpackChoice, UnpackFilter } from "./unpackheld.ts";
export type { UnpackReads, UnpackReadsDependencies, UnpackedThread } from "./unpackreads.ts";
export { createPlainReach } from "./plainreach.ts";
export type { PlainReach } from "./plainreach.ts";
export { channelPostsOnce, createProviderFacts } from "./providerfacts.ts";
export type { DescribedProvider, FactsConfig, ProviderFacts } from "./providerfacts.ts";
export { createThreadPresence } from "./threadpresence.ts";
export type { ThreadPresence } from "./threadpresence.ts";
export {
  cacheDataBytes,
  changedIdsSince,
  clockOf,
  estimateMessageBytes,
  filterCachedMessages,
  forgetCanon,
  insertSorted,
  messageIndex,
  noteMessageChanged,
  noteMessageRemoved,
  noteThreadChanged,
  reindexCanon,
  removeMessage,
  threadVersionOf,
  upsertMessage,
  upsertThread,
  versionOf,
} from "./incremental.ts";
export { DEFAULT_ROW_PX, correctionFor, estimatedHeightFor, forgetHeight, heightFor, measuredHeight, noteMeasured, rangeHeight, rowClassOf } from "./heights.ts";
export {
  ISLAND_NEWEST_DESKTOP,
  ISLAND_NEWEST_PHONE,
  ISLAND_ROWS_DESKTOP,
  ISLAND_ROWS_PHONE,
  GAP_BLANK_MIN_PX,
  GAP_COUNT_FLOOR_PLUS,
  channelLayoutFlags,
  countClosesGap,
  gapActualAt,
  gapBlankPx,
  gapCountFrom,
  gapCountShown,
  gapCountWords,
  gapForRun,
  gapHeightFromLayout,
  gapLine,
  gapPlaces,
  gapsAboveFloor,
  islandBudget,
  forgetRepliesLeftOut,
  narrowGap,
  noteRepliesLeftOut,
  placeStretch,
  planBreakOff,
  planTopTrim,
  repliesLeftOut,
  seamsBelow,
  typicalRowPx,
  timeOfId,
  withGap,
} from "./islands.ts";
export type { FillSide, GapLayoutEntries, IslandBudget, ViewGap } from "./islands.ts";
export { LAYOUT_CHARS_PER_LINE, LAYOUT_FOLDED_LINES, LAYOUT_LINE_STEP, PENDING_REPLY_BOXES_MAX, PENDING_REPLY_PX_DEFAULT, layoutReplyPx, pendingRepliesLine, pendingReplyPx, planLayoutReplies, planPendingReplies } from "./pending.ts";
export type { LayoutReply, PendingRepliesPlan } from "./pending.ts";
export type { RowClass } from "./heights.ts";
export {
  LABEL_LIMITS,
  checkLabelName,
  labelNamesOf,
  labelQueryFor,
  loneLabelName,
  withLabelState,
  withoutMenuLabels,
} from "./labels.ts";
export type { LabelNameCheck, LabelState, LabelledMessage } from "./labels.ts";
export { linkSensitive, withRenderedBody, withoutStaleHtml } from "./renderstamp.ts";
export { PICKER_HIDDEN_KEY, PICKER_HIDDEN_KEPT, createPickerHidden, parsePickerHidden } from "./pickerhidden.ts";
export type { PickerHidden, PickerHiddenStorage } from "./pickerhidden.ts";
