// The reply session: a reply open in the stream, from where it goes to putting it away
// (`#410 inline-reply-editor`, `#185 reply-new-thread`, `#1052 post-to-main`, `#846
// draft-chip-honest`, `#267 quote-reply`, `#314 reply-focus-flake`; `#624 voice-page-modularity`,
// moved from the legacy script into view/channel for the plan's step 17 move 4): the route, the
// drafts and their chip, the quoting glue, opening, closing and sending, the box docked in the
// stream, and the offer that follows the store. The stores, the columns, the channel's facts and
// the send itself are handed in; `queueOutgoingMessage`'s signature and request shape are the
// boundary the send service meets. The words, the order and the timing are the page's as they were.

import type { Message } from "../../contract/index.ts";
import type { MentionPick } from "../../foundation/index.ts";
import { createReplyState } from "./replystate.ts";
import type { ReplyRouting, ReplyState } from "./replystate.ts";

/** A column, as the reply session reads it. */
export interface ReplyColumnLike {
  readonly name: string;
  readonly mode?: string;
  readonly composer: { readonly key: string };
  readonly [key: string]: unknown;
}

/** A message, as the reply session reads it: the contract's, with its thread read loosely. */
export type ReplyMessageLike = Message & { readonly thread?: { is_root?: boolean } | null };

/** The reply's draft store, as the session reads it (core/outbox owns it). */
export interface ReplyDraftStoreLike {
  get(id: string): string | undefined;
  set(id: string, text: string): void;
  delete(id: string): void;
  has(id: string): boolean;
  ids(): string[];
  startsThread(id: string): boolean;
  setStartsThread(id: string, on: boolean): void;
  save(): boolean;
  load(): void;
}

/** What the reply session asks of the page. */
export interface ReplySessionDependencies {
  el(id: string): HTMLElement & { checked: boolean; value: string; setSelectionRange(start: number, end: number): void };
  leftEl(id: string): HTMLElement & { checked: boolean; value: string; setSelectionRange(start: number, end: number): void };
  mainColumn: ReplyColumnLike;
  columns: { main: ReplyColumnLike; side: ReplyColumnLike };
  columnWork: { active(): ReplyColumnLike; side(): boolean };
  inColumn<T>(column: ReplyColumnLike, act: () => T): T;
  eachColumn(act: (column: ReplyColumnLike) => void): void;
  inThisColumn<A extends unknown[]>(fn: (...args: A) => void): (...args: A) => void;
  screens: { screen(): string; view(): string };
  selection(): { view: string; threadId?: string | null; thread?: unknown };
  selectedChannelId(): string;
  channelStore: { current(): { scope?: string; threads?: Map<string, { id?: unknown }>; unplaced: Map<string, unknown>; messages: ReplyMessageLike[] } };
  providerFacts: { threading(): boolean };
  threadOf(message: ReplyMessageLike): string | null;
  heldThreadRecord(message: ReplyMessageLike): { id?: unknown; is_root?: boolean } | null;
  unansweredThread(message: ReplyMessageLike, record: { id?: unknown } | null): boolean;
  channelRepliesInThread(channel: string): boolean;
  removedUpstream(id?: unknown): boolean;
  threadReplies(thread: string, message: ReplyMessageLike): { count: number };
  openThreadRootId(): string | null;
  knownChannel(id?: string | null): { writable?: boolean } | null;
  /** Move a scroller by a measured delta, or bring a row into view, through the scroll owner (`#1251 scroll-single-owner`). */
  nudge(scroller: HTMLElement, delta: number): void;
  intoView(element: Element, block: string): void;
  setStatus(text: string): void;
  setTextIfChanged(node: HTMLElement, text: string): void;
  setHiddenIfChanged(node: HTMLElement, hidden: boolean): void;
  replyDrafts: ReplyDraftStoreLike;
  draftLedger: { has(kind: string, key: string): boolean; touch(kind: string, key: string, channel: string): void; drop(kind: string, key: string): void; save(): void };
  draftQueries: {
    draftsHere(): { kind: string; key: string; channel?: string }[];
    /** `#2884`: every channel's live drafts, newest first. */
    draftsEverywhere(): { kind: string; key: string; channel?: string; at?: number }[];
    draftHeld(draft: { kind: string; key: string }): boolean;
    draftLive(draft: { kind: string; key: string }): unknown;
  };
  draftRound: { next(drafts: { kind: string; key: string }[], channel: string, offScreen: (draft: { kind: string; key: string }) => boolean): { kind: string; key: string } | null };
  replySight: { keep(seen: boolean): void; crossed(now: boolean): boolean };
  quoteOwner(): {
    quickDraftMessage(key: string): string;
    quickReplyOpenKey(): string | null;
    /** The key a quick reply's draft and picks are kept under (`#2859` transfers). */
    quickReplyKey(channel: string, id: string, quote: string): string;
    openQuickDraft(key: string, row: HTMLElement): void;
    openSentenceReply(row: HTMLElement, id: string, text: string, box: { top: number; bottom: number; left: number; right: number } | null): void;
    /** `#1978 vibe-talk-cmd-d-dock-toggle`. Float this docked reply out as the floating quote-reply box. */
    openFloatedReply(row: HTMLElement, message: ReplyMessageLike, quote: string, written: string, toMain?: boolean): void;
    quickReplyOpen(): boolean;
    closeQuickReply(): void;
  };
  dictation: { stop(): void; quietKeyboard(): void; start(): void; showKeyboard(): void };
  /**
   * `#1967 vibe-talk-reader-pause-on-any-composer`. This reply sent from a composer that held the
   * read: carry the read on from where it was held. Optional: a page with no read omits it.
   */
  resumeAfterSend?: () => void;
  sideColumnUp(): boolean;
  /** Whether the reader can see the channel in the column being worked on (`#3359`). */
  channelInSight(): boolean;
  queueOutgoingMessage(entry: Record<string, unknown>, column?: ReplyColumnLike | null): Promise<unknown>;
  /** The people picked to mention in the reply to message `id` (`#2859`), and letting them go or moving them with its draft. */
  mentionPicksFor(id: string): MentionPick[];
  mentionPicksDelete(id: string): void;
  mentionPicksMove(fromKey: string, toKey: string): void;
  replyMarksRead(target: ReplyMessageLike, text: string): string | null;
  quoteBlock(quote: string): string;
  fitGrowingBox(box: HTMLElement): void;
  scheduleBackSync(): void;
  markCardBesideReply(): void;
  gatherState(): { gathered: { byReply?: boolean; parent?: string; column?: ReplyColumnLike; context?: string; thread?: string | null } | null };
  gatheredParent(): unknown;
  putRepliesBack(): void;
  rowsChosen(): unknown;
  renderChannelRows(): void;
  renderScrollTools(): void;
  renderOutgoingEverywhere(): void;
  renderOutgoingMessages(): void;
  outbox: { storageOkay(): boolean; values(): Iterable<{ inPlace?: unknown }> };
  closeThread(): void;
  /**
   * `#2815`: the link jump, with a link tap's side effects off; resolves whether the jump stands.
   * `opts.drafts` (`#2884`): taken from the Drafts list, so its Back reopens the list.
   */
  jumpToMessageLink(ref: unknown, opts?: DraftJumpOptions): Promise<boolean>;
  /** `#2815`: the held-message jump in the column worked on; resolves whether the jump stands. */
  jumpToDrawnMessage(ref: unknown, opts?: DraftJumpOptions): Promise<boolean>;
  /** `#2815`: the `:thread:` jump into a thread; resolves whether the jump stands. */
  jumpToThread(channel: string, thread: string, opts?: DraftJumpOptions): Promise<boolean>;
  captureCredential?(): () => boolean;
  /**
   * `#2884`: the channel link's jump to another channel (no message, no thread), for a main box's
   * draft there; resolves whether the jump stands. Same-channel main boxes stay `#2819`'s.
   */
  jumpToChannel(channel: string, opts?: DraftJumpOptions): Promise<boolean>;
  /** `#2884`: open the Drafts list, the chip's answer when it offers more than one draft. */
  openDraftsList(): void;
  /** `#2864`: the page's one jump, staying in the view on screen where that view can show the message. */
  jumpToMessageInPlace(ref: { service: string; channel: string; message: string; thread: null }): Promise<unknown>;
  /** `#2864`: open the folded read run `row` stands in, in place. */
  openReadRun(row: Element): void;
  focusAtEnd(box: HTMLElement): void;
  focusList(pane: unknown): void;
  followFoot(area: HTMLElement): void;
  atBottom(area: HTMLElement): boolean;
  restoreScroll(mark: unknown): void;
  captureScroll(): unknown;
  shownNode(node: Element): boolean;
  sideShowing(): boolean;
  pinsView(): { only: boolean };
  channelContexts: { values(): Iterable<{ rows: Iterable<HTMLElement> }> };
  rowMessages(li: Element): ReplyMessageLike[];
  idsOf(row: Element): string[];
  channelPane: unknown;
  sidePane: unknown;
  rowShown(row: HTMLElement): boolean;
  paneRowFor(pane: unknown, id: string): HTMLElement | null;
  nodeWithin(area: HTMLElement, node: Element | null): boolean;
  paneColumn(pane: unknown): unknown;
  layoutShown: { columns(): boolean };
  gatherReport(id: string): { gathered: number };
  channelContextKey(): string;
  focusLost(): boolean;
  isComposer(node: Element | null): boolean;
  repliesTo(id: string, messages: ReplyMessageLike[]): Set<string>;
  rowIn(list: HTMLElement, id: string): HTMLElement | null;
}

/** `#2884 vibe-talk-scheduled-send-and-drafts-list`: how a Draft jump was asked for. */
export interface DraftJumpOptions {
  /** Taken from the Drafts list: the jump's Back puts the reader back and reopens the list. */
  readonly drafts?: boolean;
}

/** One draft the chip or the Drafts list offers. */
export interface OfferedDraft {
  readonly kind: string;
  readonly key: string;
  readonly channel?: string;
  readonly at?: number;
}

/** The reply session, as the page calls it. */
export interface ReplySession {
  readonly replyState: ReplyState<ReplyColumnLike, ReplyMessageLike>;
  replyRoute(message: ReplyMessageLike, bound?: boolean, opened?: Pick<ReplyRouting, "viewThread">): ReplyRouting;
  replyBoundForThread(): boolean;
  rememberDraft(): void;
  draftMarker(messages: ReplyMessageLike[], li: Element): HTMLButtonElement | null;
  renderDraftMarkers(): void;
  noteDraft(kind: string, key: string, channel: string, written: boolean): void;
  inSight(node: HTMLElement, area: HTMLElement | null): boolean;
  renderDraftChip(): void;
  /** `#2864`: null where the reply opened, else why not; a promise where the message had to be brought back first. */
  openSentenceReply(id: string, text: string, box: { top: number; bottom: number; left: number; right: number } | null): string | null | Promise<string | null>;
  /** `#2864`: whether message `id`'s row stands on screen to open a reply on now. */
  sentenceRowShown(id: string): boolean;
  pressDraftChip(): Promise<void>;
  /** `#2884`: the drafts the chip offers now (every channel's, box off screen), newest first. */
  draftsOffScreen(): OfferedDraft[];
  /** Go to `draft` and open it, focused (`#2815`); `opts.drafts` when the Drafts list asked (`#2884`). */
  openDraft(draft: OfferedDraft, opts?: DraftJumpOptions): Promise<void>;
  cancelQuickReply(): void;
  answerQuickReplyDiscard(discard: boolean): void;
  quickReplyToStream(row: HTMLElement, message: ReplyMessageLike, text: string, opts?: { toMain?: boolean; focus?: boolean }): void;
  /** `#1978 vibe-talk-cmd-d-dock-toggle`. Float the docked quoted reply back out; false where it quotes nothing. */
  floatDockedReply(): boolean;
  openReply(messages: ReplyMessageLike[], from?: HTMLElement | null, quote?: string, focus?: boolean): void;
  renderReplyDestination(): void;
  closeReply(how?: { restore?: boolean; refocus?: boolean }): void;
  cancelReply(): void;
  answerReplyDiscard(discard: boolean): void;
  sendReply(): Promise<void>;
  replyPane(): { scroller(): HTMLElement; head(): number; foot(): number };
  replyKeysHere(): boolean;
  placeInlineReply(): void;
  placeRowsInPlaceAgain(): void;
  fitInlineRoom(): void;
  /** Ask for a waiting reply; false where a hold suppressed the ask, so a
   * caller with a hand-off to finish (`leaveColumns`) leaves it to the
   * outermost destination instead. */
  reopenPendingReply(options?: { emptyBoxLetsGo?: boolean; destinationDrawn?: boolean }): boolean;
  /** Run a destination's transition with a waiting reply held through it
   * (`#3359` review): holds nest, and only the outermost asks once it has
   * drawn, in a finally. */
  holdingPendingReply<T>(act: () => T): T;
  noteReplyFocusLeaving(event: FocusEvent): void;
  putDockedReplyAway(): void;
  replyingTo(message: ReplyMessageLike): boolean;
  markReplying(row: HTMLElement, on: boolean): void;
  followReplyStore(): void;
  anchorUnder(list: HTMLElement, id: string, message?: ReplyMessageLike | null): HTMLElement | null;
  readonly replySight: { keep(seen: boolean): void; crossed(now: boolean): boolean };
}

/** Make the reply session from the page's stores, columns and acts, handed in as they stand. */
export function createReplySession(deps: ReplySessionDependencies): ReplySession {
  const replyState = createReplyState<ReplyColumnLike, ReplyMessageLike>(deps.mainColumn);
  /** The note under a reply bound for a message's thread that has been answered since (`replyRoute`). */
  const REPLY_INTO_ANSWERED_THREAD =
    "Posts in this message's thread, as you chose. It has a reply already, so yours will not be the first.";

  /** The note under a reply to a message removed upstream, which Send refuses (`replyRoute`). `#315`. */
  const REPLY_TO_REMOVED =
    "This message was removed from the channel, so a reply to it cannot be posted. Nothing will be sent.";

  /**
   * Where a reply to `message` goes, from the view on screen. `#185 reply-new-thread`.
   *
   * WHERE THE MESSAGE IS, not where the reader happens to be looking from. Inside a thread, into
   * that thread. A thread reply seen anywhere else — All, above all — into ITS thread: on
   * 2026-10-04 a reply from All went to the main channel because the message's live copy carried no
   * thread record. A message on the main channel, thread root or not, onto the main channel as a
   * reply to it, which the provider shows as a quote or a reply link (Slack has neither, and its
   * server side threads such a reply instead). A channel registered as one conversation keeps every
   * reply in that conversation, as it always did.
   *
   * `branch` is the thread a reply could START instead: only for a main-channel message the provider
   * has already named an empty thread for, which is what makes "start a new thread here" something
   * the server can do today (every Google Chat message is the root of such a thread). A root whose
   * thread already has replies has nothing new to branch. `unknown` is a message whose thread no
   * read has stated, which the send settles before it posts — see `placeReplyTarget`.
   *
   * `into` is that same thread once somebody has answered it, for a reply the reader had already
   * bound for it (`bound`: the box ticked, or a draft kept with its tick): the box goes, as it would
   * for the thread on opening, and the reply still goes where the reader sent it — into the thread,
   * as a reply in it, saying so — not to the main channel without a word. `#185 reply-new-thread`.
   *
   * `removed` is a message removed upstream (`noteRemoved`), which the store may hold until the read
   * behind the removal lands: no reply to it goes anywhere, and Send says why (`sendReply`). It is
   * `unknown` too, so a reply queued for it before the removal came is refused where it is placed
   * (`placeReplyTarget`). `#315 removed-reply-target`: its bare copy used to read as a message on the
   * main channel, and a reply to it went there.
   *
   * `#3470 vibe-talk-system-messages`. The view is evidence about the message only
   * when the reader acts on its row there, so the route captures that thread
   * (`viewThread`) and asking again hands the opened route back. A redraw inside
   * the other column, or a selection that has moved since, therefore can't settle
   * an unplaced reply onto whatever thread a background read is working on. The
   * store's own facts are still read afresh, which is how a message a read has
   * since placed, a root somebody has answered and a removal all take effect. A
   * held record naming another thread beats the view besides: a pin or a search
   * hit drawn while a thread is selected stands in its own thread, summary-only
   * roots included, while the thread's own root and replies still post in it.
   *
   * @param {object} message
   * @param {boolean} [bound] the reader has chosen to start this message's thread with the reply
   * @param {{viewThread: string | null}} [opened] the route as opening decided it, where this asks again
   */
  function replyRoute(message: ReplyMessageLike, bound = false,
      opened?: Pick<ReplyRouting, "viewThread">): ReplyRouting {
    const viewThread = opened
      ? opened.viewThread ?? null
      : deps.selection().view === "thread" && deps.selection().threadId ? String(deps.selection().threadId) : null;
    const route: ReplyRouting =
      { viewThread, thread: null, branch: null, into: null, unknown: false, removed: false, note: "" };
    if (!deps.providerFacts.threading()) return { ...route, thread: deps.threadOf(message) };
    if (deps.removedUpstream(message.id)) return { ...route, unknown: true, removed: true, note: REPLY_TO_REMOVED };
    const record = deps.heldThreadRecord(message);
    if (viewThread && (!record || String(record.id) === viewThread)) {
      return { ...route, thread: viewThread, note: "Posts in this thread." };
    }
    const scope = deps.channelStore.current().scope;
    if (scope) return { ...route, thread: record && String(record.id) === scope ? scope : null };
    if (record && record.is_root !== true) {
      return { ...route, thread: String(record.id), note: "Posts in the thread this message belongs to." };
    }
    // Only a thread nobody has answered, by the rule the grey Thread tag goes by (`deps.unansweredThread`):
    // ticking the box on a thread that has replies after all would post into it while saying it starts
    // one. And not where a reply IS a thread reply (Slack, `deps.channelRepliesInThread`): there the reply
    // starts the message's thread already, and a box whose two states post the same thing would say
    // one of them goes to Main.
    if (record) {
      if (deps.channelRepliesInThread(deps.selectedChannelId())) return route;
      if (deps.unansweredThread(message, record)) return { ...route, branch: String(record.id) };
      return bound ? { ...route, into: String(record.id), note: REPLY_INTO_ANSWERED_THREAD } : route;
    }
    if (!deps.channelStore.current().unplaced.has(String(message.id))) return route;
    return {
      ...route, unknown: true,
      note: "This message came in live and the channel has not been read since, so whether it is " +
        "in a thread is not known yet. Send finds out first, then posts your reply where it is.",
    };
  }

  const REPLY_DRAFT_REFUSED =
    "This browser refused to store the draft, so it will be lost if you reload (private " +
    "browsing does this). It is still here until then.";

  /**
   * Whether the reply on screen is bound for its message's own thread by the reader's choice: the box
   * ticked, or a ticked reply whose thread has been answered since (`replyRoute`'s `into`).
   * `#185 reply-new-thread`.
   */
  function replyBoundForThread(): boolean {
    return Boolean(replyState.routing.into) || Boolean(replyState.routing.branch && deps.el("reply-branch").checked);
  }

  function rememberDraft(): void {
    if (!replyState.target) {
      return;
    }
    // By the id as a string, the key a reload reads them back under and `draftMarker` asks by.
    const id = String(replyState.target.id);
    const had = deps.replyDrafts.has(id);
    const before = deps.replyDrafts.get(id) || "";
    const text = deps.el("reply-text").value;
    if (text.trim()) {
      deps.replyDrafts.set(id, text);
    } else {
      // The picks stay while the box is emptied by hand: an undo brings the words back.
      deps.replyDrafts.delete(id);
    }
    deps.replyDrafts.setStartsThread(id, Boolean(text.trim()) && replyBoundForThread());
    // `#819 voice-page-quoted-reply-and-draft-chip`. Found again by the Draft chip; no newer for being unchanged.
    if ((deps.replyDrafts.get(id) || "") !== before) noteDraft("reply", id, String(replyState.channelId || deps.selectedChannelId() || ""), deps.replyDrafts.has(id));
    // `#193 compose-draft-loss`. The row's Draft comes and goes with the draft.
    if (deps.replyDrafts.has(id) !== had) renderDraftMarkers();
    // ...and SAY SO when the browser refuses. The read-back was here from the start and its answer
    // was thrown away, which made it a comment: a reader in private browsing was told a draft was
    // kept by the fact that nothing said otherwise, and lost it on reload. Same idiom as the reading
    // width and the microphone settings, which both report the refusal where the control is.
    //
    // On failure only. This line also carries "Not posted: …", and typing after a failed send is not
    // a reason to take the reason away.
    if (!deps.replyDrafts.save()) {
      deps.el("reply-state").textContent = REPLY_DRAFT_REFUSED;
    }
  }

  // --- a reply still being written, on its message's row ------------------------------------------
  //
  // `#193 compose-draft-loss`. A draft is kept per message, but nothing on the list said which message
  // had one: after a reload, or a sign-in that sent the reader away and back, they had to remember which
  // message they were answering. So a row with a saved reply draft carries Draft — a pencil and the word,
  // in the accent, beside Reply — which opens Reply with the draft, as Reply itself does. It goes when
  // the draft is sent or emptied. One button on every row, hidden where there is no draft, so marking a
  // row never has to find a place among its controls.

  /**
   * A row's Draft. `messages` are the row's, and the draft is its first constituent's, the one Reply
   * answers.
   *
   * Named "Draft reply" to a screen reader, which hears the button without the row beside it, and
   * never with the draft's text: the row already says what the message is.
   *
   * @param {Array<object>} messages
   * @param {HTMLLIElement} li
   */
  function draftMarker(messages: ReplyMessageLike[], li: Element): HTMLButtonElement | null {
    const row = li as HTMLElement & { draftMarker?: HTMLButtonElement | null };
    const marker = document.createElement("button");
    marker.className = "draft-marker";
    marker.setAttribute("type", "button");
    marker.setAttribute("aria-label", "Draft reply");
    marker.setAttribute("title", "You started a reply to this message and have not sent it. Open it in Reply.");
    marker.textContent = "Draft";
    marker.hidden = !deps.replyDrafts.has(String((messages[0] as ReplyMessageLike).id));
    marker.addEventListener("click", deps.inThisColumn(() => openReply(messages, li)));
    row.draftMarker = marker;
    return marker;
  }

  /**
   * Every row's Draft, after a draft was started, sent or emptied: the rows on screen in each column,
   * and the rows a view keeps for when it is shown again.
   */
  function renderDraftMarkers(): void {
    /** @type {(HTMLElement & { draftMarker?: HTMLButtonElement | null })[]} */
    const rows = [];
    deps.eachColumn(() => rows.push(.../** @type {HTMLLIElement[]} */ ([...deps.el("discord-log").children, ...deps.el("pinned-log").children])));
    for (const held of deps.channelContexts.values()) rows.push(...(held.rows || []));
    for (const row of rows) {
      const first = deps.rowMessages(row)[0];
      const marker = (row as { draftMarker?: HTMLButtonElement | null }).draftMarker;
      if (!marker || !first) continue;
      const hidden = !deps.replyDrafts.has(String(first.id));
      if (marker.hidden !== hidden) marker.hidden = hidden;
    }
  }

  // --- every draft, found again: the Draft chip ----------------------------------------------------
  //
  // `#819 voice-page-quoted-reply-and-draft-chip`. The owner lost a dictated reply: written in a quick reply,
  // closed, and nowhere to be seen. A draft kept where nothing on the screen shows it is a draft lost. So a
  // chip over the list, in the accent, says Draft whenever the channel on screen holds one anywhere: the main
  // box or a thread's, a reply in the stream, a quick reply. A tap goes to the newest and opens it, focused;
  // with several, each tap goes to the next, newest first, round to the newest again. The drafts are their
  // own stores' (`channelDrafts`, `deps.replyDrafts`, `quickDrafts`); where and when each was written is the
  // ledger's (`deps.draftLedger`), and a draft written before the ledger kept its place is found too, oldest.

  /** Which draft the chip's next tap goes to: the one after the last it went to (web/src/core/outbox `createDraftRound`). */

  /**
   * A draft was written (or emptied): kept in the ledger with its channel and the time, or let go, and the chip
   * drawn again.
   *
   * @param {import("./src/core/outbox/index.ts").DraftKind} kind
   * @param {string} key
   * @param {string} channel
   * @param {boolean} written
   */
  function noteDraft(kind: string, key: string, channel: string, written: boolean): void {
    const had = deps.draftLedger.has(kind, key);
    if (written && channel) deps.draftLedger.touch(kind, key, channel);
    else deps.draftLedger.drop(kind, key);
    deps.draftLedger.save();
    // Drawn again where a draft came or went, or was emptied (one the ledger never knew of counts too); a
    // keystroke in one already counted changes nothing shown.
    if (!written || had !== deps.draftLedger.has(kind, key)) renderDraftChip();
  }




  /**
   * Whether `node` is shown, drawn, and — given the list `area` it scrolls in — has any of itself inside what
   * that list shows. Where the page cannot measure, shown is on screen.
   *
   * @param {HTMLElement} node
   * @param {HTMLElement | null} area
   */
  function inSight(node: HTMLElement, area: HTMLElement | null): boolean {
    if (!deps.shownNode(node)) return false;
    if (typeof node.getClientRects === "function" && node.getClientRects().length === 0) return false;
    if (!area || typeof node.getBoundingClientRect !== "function" || typeof area.getBoundingClientRect !== "function") return true;
    const box = node.getBoundingClientRect();
    const frame = area.getBoundingClientRect();
    return box.bottom > frame.top && box.top < frame.bottom;
  }

  /**
   * `#846 draft-chip-honest`. Whether `draft`'s own box is on screen: the box at a column's foot that holds it,
   * its reply open in the stream and scrolled into view, or its quick reply open. The owner: "Our draft button
   * pops up even when the composer is on the screen. It should just be for jumping to it when off screen".
   *
   * @param {import("./src/core/outbox/index.ts").DraftEntry} draft
   */
  function draftOnScreen(draft: { kind: string; key: string }): boolean {
    if (draft.kind === "composer") {
      return [deps.columns.main, ...(deps.sideShowing() ? [deps.columns.side] : [])].some((column) => column.composer.key === draft.key &&
        deps.inColumn(column, () => inSight(deps.el("channel-compose-text"), null)));
    }
    if (draft.kind === "reply") {
      return Boolean(replyState.docked && replyState.target && String(replyState.target.id) === draft.key) &&
        inSight(deps.el("reply-text"), replyPane().scroller());
    }
    return deps.quoteOwner().quickReplyOpenKey() === draft.key;
  }

  /**
   * Every channel's drafts whose box is not on screen, newest first: what the chip offers
   * (`#2884 vibe-talk-scheduled-send-and-drafts-list`; the channel on screen's alone before).
   */
  function draftsOffScreen(): OfferedDraft[] {
    return deps.draftQueries.draftsEverywhere().filter((draft) => !draftOnScreen(draft));
  }

  /**
   * Whether the reply open in the stream was in sight when the chip was last drawn: a scroll redraws the chip
   * only when that changes (`draftChipFrame`). Kept by every drawing, so it is never stale. One owner in
   * web/src/view/shell/draftsight.ts (`#624 voice-page-modularity`).
   *
   * @type {import("./src/view/shell/index.ts").ReplySight}
   */

  /**
   * The chip: up while any channel holds a draft whose box is off screen, saying how many where there are
   * several (`#846 draft-chip-honest`; every channel's since `#2884`, whose list opens for several).
   */
  function renderDraftChip(): void {
    deps.replySight.keep(Boolean(replyState.docked) && inSight(deps.el("reply-text"), replyPane().scroller()));
    const chip = deps.leftEl("draft-chip");
    const count = draftsOffScreen().length;
    const hidden = count === 0;
    if (chip.hidden !== hidden) chip.hidden = hidden;
    deps.setTextIfChanged(deps.leftEl("draft-chip-label"), count > 1 ? `Drafts (${count})` : "Draft");
    const title = count > 1
      ? `${count} replies or messages you started and have not sent. Tap for the list.`
      : "A reply or message you started and have not sent. Tap to open it.";
    if (chip.getAttribute("title") !== title) chip.setAttribute("title", title);
  }

  /**
   * The row drawing message `id` in a list on screen, and its column: the left column's first, then the
   * right's while it shows a thread or the cards.
   *
   * @param {string} id
   * @returns {{row: HTMLLIElement, column: ColumnFields} | null}
   */
  function draftRow(id: string, hidden = false): { column: ReplyColumnLike; row: HTMLElement } | null {
    for (const column of [deps.columns.main, ...(deps.sideColumnUp() ? [deps.columns.side] : [])]) {
      const row = deps.inColumn(column, () => /** @type {HTMLLIElement | undefined} */ (
        [...deps.el("discord-log").children].find((li) => ((li as HTMLElement).hidden === hidden) &&
          deps.rowMessages(li).some((message) => String(message.id) === id))));
      if (row) return { row: row as unknown as HTMLElement, column };
    }
    return null;
  }

  /** `#2864 vibe-talk-react-keeps-reading`. Whether message `id`'s row stands on screen to open a reply on now. */
  function sentenceRowShown(id: string): boolean {
    return draftRow(id) !== null;
  }

  /**
   * The link reference a draft's message is jumped to by (`#2815 vibe-talk-draft-jump-pushes-back`):
   * its channel, its id, and its thread where a held record names one it answers in (a root names
   * none, as `deepLinkRefOf` reads it).
   */
  function draftRef(id: string, channel: string): { service: string; channel: string; message: string; thread: string | null } {
    const held = deps.channelStore.current().messages.find((message) => String(message.id) === id);
    const record = held ? deps.heldThreadRecord(held) : null;
    return {
      service: "", channel, message: id,
      thread: record && record.is_root !== true && record.id ? String(record.id) : null,
    };
  }

  /**
   * Go to `draft` and open it, focused (`#2815`): every move is a link jump, so Back returns to
   * where the reader was — a drawn row by the held-message jump in its own column, a message not
   * drawn by the message jump with its thread, a thread's box by the `:thread:` jump. A main box
   * is reached as it always was, by leaving the thread (`#2819` owns its jump). Nothing opens or
   * focuses unless the jump still stands and its row or box is the draft's: a Back during the jump
   * leaves the reader on the restored spot.
   *
   * @param {import("./src/core/outbox/index.ts").DraftEntry} draft
   */
  async function openDraft(draft: OfferedDraft, opts: DraftJumpOptions = {}): Promise<void> {
    const held = deps.captureCredential?.() ?? (() => true);
    if (!held()) return;
    const jumpOpts: DraftJumpOptions = opts.drafts ? { drafts: true } : {};
    const here = String(deps.selectedChannelId() || "");
    if (draft.kind === "composer") {
      let thread = null;
      try {
        thread = JSON.parse(draft.key)[1] || null;
      } catch (_error) {
        thread = null;
      }
      const shows = () => [deps.columns.main, ...(deps.sideShowing() ? [deps.columns.side] : [])].find((column) => column.composer.key === draft.key) || null;
      let column = shows();
      if (!column && thread) {
        const stands = await deps.jumpToThread(String(draft.channel || here), String(thread), jumpOpts);
        if (!stands) return;
        column = shows();
      } else if (!column && draft.channel && draft.channel !== here) {
        // `#2884`: a main box's draft in another channel, by the channel link's own jump; arrived on a
        // thread there, the thread is left for the main box as on this channel.
        const stands = await deps.jumpToChannel(draft.channel, jumpOpts);
        if (!stands) return;
        column = shows();
        if (!column) {
          await deps.closeThread();
          column = shows();
        }
      } else if (!column) {
        await deps.closeThread();
        column = shows();
      }
      // The box at the foot stands aside while a reply is open in the stream: that reply put down, its draft kept.
      if (!held()) return;
      if (column && replyState.docked) closeReply({ restore: false, refocus: false });
      if (column) deps.inColumn(column, () => deps.focusAtEnd(deps.el("channel-compose-text")));
      return;
    }
    const id = draft.kind === "reply" ? draft.key : deps.quoteOwner().quickDraftMessage(draft.key);
    const channel = String(draft.channel || here);
    // A row drawn here is the draft's only where the draft is this channel's: ids are per channel.
    const drawn = channel === here ? draftRow(id) : null;
    const stands = drawn
      ? await deps.inColumn(drawn.column, () => deps.jumpToDrawnMessage(draftRef(id, channel), jumpOpts))
      : await deps.jumpToMessageLink(draftRef(id, channel), jumpOpts);
    if (!stands || !held()) return;
    const found = draftRow(id);
    if (!found) {
      deps.setStatus("That draft's message is not in this channel's list now; it is kept until it is.");
      return;
    }
    const { row, column } = found;
    deps.inColumn(column, () => {
      if (draft.kind === "reply") {
        // To the draft's own message first, where the row draws it among others: Reply answers the first.
        const messages = deps.rowMessages(row);
        const own = messages.filter((message) => String(message.id) === id);
        openReply([...own, ...messages.filter((message) => String(message.id) !== id)], row);
      }
      else deps.quoteOwner().openQuickDraft(draft.key, row);
    });
  }

  /**
   * `#821 voice-page-read-aloud-react`. React, from a paused read: the quick reply on the words it held, on the
   * row drawing their message, focused, its draft kept and found as any quick reply's; and the microphone
   * started in the box where the browser can hear (the press is the gesture it needs), else the line says to
   * use the keyboard's. The read stays paused behind it: carrying on is the reader's own tap.
   *
   * `#2864 vibe-talk-react-keeps-reading`: never a silent no-op. A row folded away in a read run is opened in
   * place, and a message no list draws now is brought back by the page's one jump, in the view on screen
   * (`jumpToMessageInPlace`, which lands through the shared landing), before the reply opens on it. The answer
   * is null where the reply opened, else why it could not, for React to say in words; at once where the row
   * stands on screen, after the jump where it had to be brought back.
   *
   * @param {string} id
   * @param {string} text
   * @param {{top: number, bottom: number, left: number, right: number} | null} box
   */
  function openSentenceReply(id: string, text: string, box: { top: number; bottom: number; left: number; right: number } | null): string | null | Promise<string | null> {
    const found = draftRow(id);
    if (found) return openSentenceReplyOn(found, id, text, box);
    const hidden = draftRow(id, true);
    if (hidden) {
      // Folded into a run of read messages: that run opened in place, and the reply on the row it shows.
      if (hidden.row.hasAttribute("data-read-run")) deps.inColumn(hidden.column, () => deps.openReadRun(hidden.row));
      const opened = draftRow(id);
      if (opened) return openSentenceReplyOn(opened, id, text, null);
      // Drawn but kept out of sight by what the list shows now: a jump would land on nothing seen.
      return "React could not open a reply: a filter or a fold is keeping that message out of the list right now.";
    }
    const stands = deps.captureCredential?.() ?? (() => true);
    if (!stands()) return "React could not open a reply: the sign-in changed.";
    return (async () => {
      // Not drawn at all (the list's window let it go): brought back by the page's one jump, in this view.
      await deps.jumpToMessageInPlace({ service: "", channel: String(deps.selectedChannelId() || ""), message: id, thread: null });
      if (!stands()) return "React could not open a reply: the sign-in changed.";
      const shown = draftRow(id);
      if (!shown) return "React could not open a reply: that message is not on screen, and it could not be brought back.";
      const landed = shown;
      deps.inColumn(landed.column, () => deps.intoView(landed.row, "center"));
      // Where it stands now, not where it stood before it was brought back.
      return openSentenceReplyOn(landed, id, text, null);
    })();
  }

  /** `openSentenceReply` on the row found for it: null where the quick reply opened, else why not. */
  function openSentenceReplyOn(found: { column: ReplyColumnLike; row: HTMLElement }, id: string, text: string,
      box: { top: number; bottom: number; left: number; right: number } | null): string | null {
    // `#829 voice-page-dictation-polish`: the keyboard kept down from before the box takes the focus. A reply
    // opened while one listens (React again) stops that listening first, whose end would give the keyboard back.
    deps.dictation.stop();
    deps.dictation.quietKeyboard();
    deps.inColumn(found.column, () => deps.quoteOwner().openSentenceReply(found.row, id, text, box));
    if (!deps.el("quick-reply").hidden) {
      deps.dictation.start();
      return null;
    }
    deps.dictation.showKeyboard();
    return "React could not open a reply on that message.";
  }

  /**
   * `#821 voice-page-read-aloud-react`. Speaking into the quick reply (web/src/view/composer `createDictation`):
   * what it settles on is kept as the draft, as typing is.
   */

  /**
   * A tap on the chip: with several drafts off screen, the Drafts list (`#2884
   * vibe-talk-scheduled-send-and-drafts-list`); with one, that draft, opened as `#2815` opens it.
   */
  async function pressDraftChip(): Promise<void> {
    // A quick reply open is put away, its words kept as its draft (not put down into the stream as a tap
    // elsewhere would): the chip goes on from it.
    if (deps.quoteOwner().quickReplyOpen()) deps.quoteOwner().closeQuickReply();
    if (draftsOffScreen().length > 1) {
      deps.openDraftsList();
      return;
    }
    // `#846 draft-chip-honest`. Only the drafts off screen: the one just opened, on screen now, is passed over.
    const next = deps.draftRound.next(deps.draftQueries.draftsEverywhere(), String(deps.selectedChannelId() || ""), (draft) => !draftOnScreen(draft));
    if (!next) {
      renderDraftChip();
      return;
    }
    await openDraft(next);
  }

  // --- quoting part of a message in the reply to it ------------------------------------------------
  //
  // `#267 quote-reply`, `#726 vt-selection-chip`, `#727 vt-selection-quick-reply`. The deps.selection Quote
  // reply would quote, the Quoted reply chip under it, and the quick reply the chip opens are
  // web/src/view/channel's (`createQuoting`, with QUOTE_HOLD_MS, QUOTE_REPLY_TITLE and the chip's and box's
  // measures; `#624 voice-page-modularity`), whose head says what each does and why. Where a reply posts,
  // the outbox and the row's Reply label are here, handed to it.

  /**
   * `#846 draft-chip-honest`. Cancel on the quick reply: with words in it, "Discard this draft?" first; with
   * none, it closes at once. Esc and a tap elsewhere keep the words, as before.
   */
  function cancelQuickReply(): void {
    if (!deps.el("quick-reply-text").value.trim()) {
      deps.quoteOwner().closeQuickReply();
      return;
    }
    deps.setHiddenIfChanged(deps.leftEl("quick-reply-discard"), false);
    deps.leftEl("quick-reply-discard-no").focus({ preventScroll: true });
  }

  /**
   * The quick reply's answer to "Discard this draft?": Yes empties it and closes it, its draft gone from the
   * device and the Draft chip; No leaves it open, focused.
   *
   * @param {boolean} discard
   */
  function answerQuickReplyDiscard(discard: boolean): void {
    deps.setHiddenIfChanged(deps.leftEl("quick-reply-discard"), true);
    if (!discard) {
      if (deps.quoteOwner().quickReplyOpen()) deps.leftEl("quick-reply-text").focus({ preventScroll: true });
      return;
    }
    deps.el("quick-reply-text").value = "";
    deps.quoteOwner().closeQuickReply();
  }

  /**
   * `#727 vt-selection-quick-reply`. A quick reply put down by a tap outside it with words in it: they, under
   * their quote, become the message's reply draft, ahead of any draft it had (a blank line between), and its
   * reply opens in the stream under it, shown and open, as Reply opens it, in the column drawing it. Without
   * taking the focus: the tap was going somewhere, and the reader sees the box without being put in it.
   * Docking (`#1315 floating-reply-dock`) asks for the focus, and for its Post to main choice (`opts`).
   *
   * @param {HTMLElement} row the row the box was opened on
   * @param {any} message
   * @param {string} text the quote and what was written
   */
  function quickReplyToStream(row: HTMLElement, message: ReplyMessageLike, text: string, opts: { toMain?: boolean; focus?: boolean } = {}): void {
    const id = String(message.id);
    const prior = deps.replyDrafts.get(id) || "";
    deps.replyDrafts.set(id, prior.trim() ? `${text}\n\n${prior}` : text);
    deps.replyDrafts.save();
    noteDraft("reply", id, String(deps.selectedChannelId() || ""), true);
    renderDraftMarkers();
    // The row the box was opened on, unless a redraw has replaced it since: then the one drawing the message.
    const drawn = row.parentNode && deps.rowShown(row) ? row : deps.paneRowFor(deps.channelPane, id) || deps.paneRowFor(deps.sidePane, id);
    const column = drawn && listPane(drawn) === deps.sidePane ? deps.columns.side : deps.columns.main;
    deps.inColumn(column, () => {
      openReply(drawn ? deps.rowMessages(drawn) : [message], drawn, "", Boolean(opts.focus));
      // `#1315 floating-reply-dock`. Docking carries the floating box's Post to main choice with
      // the draft, where a tap outside's put-down leaves it behind: ticked here, after the open
      // has unticked it as every open does, and the destination said again under the box.
      if (opts.toMain && !deps.el("reply-to-main-row").hidden) {
        deps.el("reply-to-main").checked = true;
        renderReplyDestination();
      }
    });
  }


  /**
   * `#1978 vibe-talk-cmd-d-dock-toggle`. The floating half of the dock toggle, from the stream
   * box: a docked reply that opens with a quote floats back out as the quote-reply box, its
   * words past the quote and its Post to main choice carried, the stream draft given up to
   * the floating box's own draft so the words live in one place. A plain reply (no quote at
   * its head) has no floating form and stays docked: false, and nothing moves.
   */
  function floatDockedReply(): boolean {
    if (!replyState.docked || !replyState.target) return false;
    const target = replyState.target;
    const id = String(target.id);
    const channel = String(replyState.channelId || deps.selectedChannelId() || "");
    const lines = String(deps.el("reply-text").value || "").replace(/\r\n?/g, "\n").split("\n");
    let at = 0;
    const quoted: string[] = [];
    while (at < lines.length && /^\s*>/.test(lines[at] as string)) {
      quoted.push((lines[at] as string).replace(/^\s*> ?/, ""));
      at += 1;
    }
    const quote = quoted.join(" ").replace(/\s+/g, " ").trim();
    if (quote === "") return false;
    while (at < lines.length && (lines[at] as string).trim() === "") at += 1;
    const written = lines.slice(at).join("\n");
    const before = deps.paneRowFor(deps.channelPane, id) || deps.paneRowFor(deps.sidePane, id) ||
      (replyState.list ? deps.rowIn(replyState.list, id) : null);
    if (!before) return false;
    const toMain = !deps.el("reply-to-main-row").hidden && deps.el("reply-to-main").checked;
    closeReply({ restore: false, refocus: false });
    // The stream draft closeReply just kept is the floating box's draft now.
    deps.replyDrafts.delete(id);
    if (deps.outbox.storageOkay()) deps.replyDrafts.save();
    noteDraft("reply", id, channel, false);
    renderDraftMarkers();
    const row = deps.paneRowFor(deps.channelPane, id) || deps.paneRowFor(deps.sidePane, id) || before;
    // In the column the docked reply was opened from, which Cmd+D doesn't run in:
    // the floating box decides its route there, as docking it back down does.
    deps.inColumn(replyState.column,
      () => deps.quoteOwner().openFloatedReply(row as HTMLElement, target, quote, written, toMain));
    // `#2859`: the picks move with the words into the floating box's draft.
    if (deps.quoteOwner().quickReplyOpen()) {
      deps.mentionPicksMove(id, deps.quoteOwner().quickReplyKey(channel, id, quote));
    }
    return deps.quoteOwner().quickReplyOpen();
  }

  /**
   * Open Reply on one specific row: its box in the stream of the column Reply was pressed in, under the
   * message and its replies (`dockReply`, `#410 inline-reply-editor`). There is no reply screen.
   *
   * THE ANSWER GOES TO THE FIRST CONSTITUENT, and the line beside "Your reply" says which id that is.
   *
   * `#247 reply-continuity`. `from` is the row Reply was pressed on, when it was pressed on one: it stays
   * where it is on the screen, and the box opens under it and its replies.
   *
   * `#267 quote-reply`. `quote` is the text selected in the message when Reply was Quote reply: the box
   * opens with it quoted, over any draft, and focused with the caret under it. `focus`: the box takes
   * the focus, as it does whenever the reader opens it; a reply the page reopens by itself
   * (`reopenPendingReply`) leaves the keys where they are.
   *
   * @param {Array<object>} messages
   * @param {HTMLElement | null} [from]
   * @param {string} [quote]
   * @param {boolean} [focus]
   */
  function openReply(messages: ReplyMessageLike[], from: Element | null = null, quote = "", focus = true): void {
    // `#407 unpack-row-parity`. A row unpacked under the cards acts in the right column, which shows no
    // thread to answer in or come back to: its reply is the left column's, drawn in the cards' list.
    if (deps.columnWork.side() && deps.columns.side.mode !== "thread") {
      deps.inColumn(deps.columns.main, () => openReply(messages, from, quote, focus));
      return;
    }
    // Only on the channel's lists, where every Reply is: with none on screen the draft waits for its row.
    if (deps.screens.screen() !== "main" || deps.screens.view() !== "discord") return;
    replyState.pending = null;
    // `#410 inline-reply-editor`. A reply already open in the stream is put down first, its words kept as
    // Cancel keeps them and what it gathered put back, and the box moves to this message: the row pressed
    // stays where it was on the screen while the first box leaves from above it.
    if (replyState.docked) {
      const list = from && from.parentNode ? /** @type {HTMLElement} */ (from.parentNode) : null;
      const id = from ? deps.idsOf(from)[0] : undefined;
      const top = list && from && deps.shownNode(from) ? from.getBoundingClientRect().top : NaN;
      closeReply({ restore: false, refocus: false });
      if (list && id !== undefined) {
        holdRowAt(listPane(list as HTMLElement) as { scroller(): HTMLElement }, list as HTMLElement, id, top);
        from = deps.rowIn(list as HTMLElement, id) || from;
      }
    }
    const message = messages[0] as ReplyMessageLike;
    replyState.target = message;
    replyState.channelId = deps.selectedChannelId();
    // `#185 reply-new-thread`. Offered only where a new thread is possible, and never carried over
    // from the last reply: the default is to answer where the message is. Only this message's own kept
    // draft brings its tick back (`deps.replyDrafts.startsThread`) — or, where its thread has been answered since,
    // the thread it was bound for (`replyRoute`'s `into`).
    // `#419 threads-view-main-messages`. A main-channel message among the Threads view's cards is answered to
    // make it a thread: bound for its new thread where the service starts one on the reply's say-so.
    const starts = Boolean(from && from.hasAttribute("data-main-row"));
    const bound = (deps.replyDrafts.has(String(message.id)) && deps.replyDrafts.startsThread(String(message.id))) || starts;
    replyState.routing = replyRoute(message, bound);
    deps.el("reply-branch").checked = Boolean(replyState.routing.branch) && bound;
    deps.el("reply-branch-row").hidden = !replyState.routing.branch;
    // `#1052 post-to-main`: offered only where this reply would join a thread, and never ticked
    // on open — no draft brings it back either, so the destination is chosen each time.
    deps.el("reply-to-main").checked = false;
    deps.el("reply-to-main-row").hidden = !(replyState.routing.thread || replyState.routing.into);
    replyState.column = deps.columnWork.active();
    deps.el("reply-target-meta").textContent = `to ${
      message.author_is_bot ? `${message.author} (bot)` : String(message.author)
    } · id ${message.id}`;
    const draft = deps.replyDrafts.get(String(message.id)) || "";
    // The quote over the draft, once: a draft that already begins with this very quote keeps one.
    const block = quote ? deps.quoteBlock(quote) : "";
    const opened = block && !draft.startsWith(block) ? `${block}${draft}` : draft;
    deps.el("reply-text").value = opened;
    replyState.quote = block ? { opened, draft } : null;
    deps.el("reply-state").textContent = "";
    // Where it posts is said first: the line it takes is part of the box's height, and the room left
    // over the box is what the row answered is kept in view in.
    renderReplyDestination();
    deps.setHiddenIfChanged(deps.el("reply-discard"), true);
    dockReply(from);
    deps.fitGrowingBox(deps.el("reply-text"));
    // `#846 draft-chip-honest`. Its draft is on screen now, and the box at the foot stands aside for it.
    renderDraftChip();
    // `#2395`: the box at its opened height, docked at the foot, never over the row it answers. Not
    // for a Quote reply: its words are in the box, read where they were selected, and the post being
    // quoted stays pixel-still (`#2063`, the owner's own ask for exactly that act). A Quote reply's
    // dock is capped at the quoted post's last line instead (`#2119`, `dockReplyAtFoot`): stood
    // again here, at the height the fit just gave it, in the same pass that opens it.
    if (!block && footDock && replyState.list && replyState.target) {
      keepAnsweredRowClear(replyState.list, String(replyState.target.id), footDock.mount, replyPane());
    } else if (block && footDock) {
      footDock.place();
    }
    if (replyState.docked && replyState.list && replyState.target) gatherAfterOpen(replyState.list, String(replyState.target.id));
    if (!focus) return;
    // The box came up to be written in: it takes the focus, the caret under a quote or after a draft.
    // Without moving either list, which has rules of its own about where the reader is.
    const box = deps.el("reply-text");
    box.focus({ preventScroll: true });
    const caret = block ? block.length : opened.length;
    if (typeof box.setSelectionRange === "function") box.setSelectionRange(caret, caret);
  }

  /**
   * Say where Send will post, in the words of the choice the reader has made. Silent for a plain
   * main-channel reply, which is what Reply has always done and needs no note.
   */
  function renderReplyDestination(): void {
    const note = deps.el("reply-destination");
    note.textContent = !deps.el("reply-to-main-row").hidden && deps.el("reply-to-main").checked
      ? "Posts in the main channel as a new thread, as a reply to this message."
      : replyState.routing.branch
        ? deps.el("reply-branch").checked
          ? "Posts in a new thread on this message, as its first reply."
          : "Posts in the main channel as a reply to this message."
        : replyState.routing.note;
    note.hidden = note.textContent === "";
  }

  /**
   * Put the reply down, its words kept as a draft: Cancel, Back and Escape.
   *
   * `#410 inline-reply-editor`. The box leaves the stream with nothing moving (`restore`, see
   * `leaveDockedReply`), and the keys go to its list where they were in the box (`refocus`). The page
   * putting a reply away because the column changed under it — another channel, another thread, the
   * call's view — asks for neither: the reader is going elsewhere.
   *
   * @param {{restore?: boolean, refocus?: boolean}} [how]
   */
  function closeReply(how: { restore?: boolean; refocus?: boolean } = {}): void {
    const { restore = true, refocus = true } = how;
    // `#267 quote-reply`. A quote put in the box and left as it was is not a reply begun: the draft
    // that was there before it is what is kept.
    if (replyState.quote && deps.el("reply-text").value === replyState.quote.opened) deps.el("reply-text").value = replyState.quote.draft;
    const quoted = replyState.quote !== null;
    replyState.quote = null;
    rememberDraft();
    const id = replyState.target ? String(replyState.target.id) : null;
    replyState.target = null;
    deps.setHiddenIfChanged(deps.el("reply-discard"), true);
    if (replyState.docked && id !== null) leaveDockedReply(id, { restore, refocus, quoted });
    // `#846 draft-chip-honest`. The draft is off screen now, and the box at the foot back.
    renderDraftChip();
  }

  /**
   * `#846 draft-chip-honest`. Cancel: put the reply away. With words it would keep as a draft, it asks first,
   * "Discard this draft?", under the box (`answerReplyDiscard`); with none, it goes at once. Esc and Back keep
   * the words (`closeReply`). The owner: Cancel asks, "and Yes really deletes it".
   */
  function cancelReply(): void {
    const text = deps.el("reply-text").value;
    // What putting it away would keep: a quote put in and left as it was keeps the draft from before it.
    const kept = replyState.quote && text === replyState.quote.opened ? replyState.quote.draft : text;
    if (!replyState.target || !kept.trim()) {
      closeReply();
      return;
    }
    deps.setHiddenIfChanged(deps.el("reply-discard"), false);
    // Stood at the foot again in this same call (`#2063`): the question grows the box,
    // and its buttons are pressed where they are drawn, not a watcher later.
    if (footDock) footDock.place();
    // Into view as it takes the focus: under the box, it may open below the list's foot.
    deps.el("reply-discard-no").focus();
  }

  /**
   * The answer to "Discard this draft?": Yes empties the box and puts the reply away, so the draft is gone from
   * the page and the device (`rememberDraft`), its row's Draft mark and the Draft chip's count with it; No
   * leaves the box open as it was, focused.
   *
   * @param {boolean} discard
   */
  function answerReplyDiscard(discard: boolean): void {
    deps.setHiddenIfChanged(deps.el("reply-discard"), true);
    if (!discard) {
      if (replyState.target) deps.el("reply-text").focus({ preventScroll: true });
      return;
    }
    replyState.quote = null;
    deps.el("reply-text").value = "";
    closeReply();
  }

  /** Hand the captured target and text to the same durable deps.outbox as the normal composer. */
  async function sendReply(): Promise<void> {
    if (!replyState.target) return;
    const text = deps.el("reply-text").value;
    if (!text.trim()) {
      deps.el("reply-state").textContent = "Nothing to send yet — write something first.";
      return;
    }
    const channel = replyState.channelId;
    const target = replyState.target;
    if (deps.knownChannel(channel)?.writable === false) {
      deps.el("reply-state").textContent = "This channel is read-only.";
      return;
    }
    const route = replyState.routing;
    // `#315 removed-reply-target`. A reply to a message removed upstream goes nowhere: the words stay in
    // the box, and nothing is queued to hold up what the reader writes next in the channel.
    if (route.removed) {
      deps.el("reply-state").textContent = "Not sent: the message you are answering was removed from the channel.";
      return;
    }
    rememberDraft();
    const branch = route.branch && deps.el("reply-branch").checked ? route.branch : null;
    // `#1052 post-to-main`: ticked where offered, the reply lands in the main channel as a new
    // thread answering this message, so it draws there, not in place under it here.
    const toMain = !deps.el("reply-to-main-row").hidden && deps.el("reply-to-main").checked;
    // `#2859`: the picks ride with the send; the outbox makes each one a real mention.
    const mentions = deps.mentionPicksFor(String(target.id));
    // `#3470 vibe-talk-system-messages`: where the answered message stands, captured now
    // beside `marksRead`. The destination won't do, since post-to-main nulls it while the
    // target still stands in its thread, and by the time the send confirms this channel may
    // be off screen. A branch or an `into` thread is the one the target roots, which is
    // where it stands either way, so both serve where nothing better names it. The held
    // record covers a root only its summary names, but it's the current channel's canon,
    // so a reply whose channel has moved on takes the target's own record alone. An
    // unplaced target names nothing yet; dispatch fills it in when it places the reply.
    const held = String(channel) === String(deps.selectedChannelId()) ? deps.heldThreadRecord(target) : null;
    const marksReadThread = route.thread || (held?.id ? String(held.id) : null) || deps.threadOf(target) ||
      route.branch || route.into || null;
    const completion = deps.queueOutgoingMessage({
      channel, threadId: toMain ? null : branch || route.into || route.thread, replyTo: String(target.id), text,
      ...(mentions.length > 0 ? { mentions } : {}),
      ...(toMain ? { postToMain: true } : {}),
      // `#467 inline-send-in-place`. Sent from the box in the stream: its row is drawn where that box was,
      // under the message it answers, until the reply itself is drawn (`placeOutgoingInPlace`).
      ...(replyState.docked && !toMain ? { inPlace: String(target.id) } : {}),
      // `#500 sent-receipts-pile-up`. And in which list: the Threads view's cards, where Main may draw the
      // same message on the left.
      ...(replyState.docked && !toMain && replyState.list === deps.leftEl("side-cards") ? { inCards: true } : {}),
      // `#300 reply-marks-read`. A targeted reply marks the message it answers, wherever it goes, unless
      // its quote covers too little of it (`#728 vt-quote-read-threshold`).
      marksRead: deps.replyMarksRead(target, text),
      marksReadThread,
      // Not where to post yet: the send reads the channel first. See `placeReplyTarget`.
      ...(route.unknown ? { placement: "unknown" } : {}),
    }, replyState.docked ? replyState.column : null);
    deps.replyDrafts.delete(String(target.id));
    deps.mentionPicksDelete(String(target.id));
    deps.replyDrafts.setStartsThread(String(target.id), false);
    if (deps.outbox.storageOkay()) deps.replyDrafts.save();
    noteDraft("reply", String(target.id), String(replyState.channelId || ""), false);
    renderDraftMarkers();
    replyState.quote = null;
    deps.el("reply-text").value = "";
    deps.el("reply-state").textContent = "";
    // `#1967 vibe-talk-reader-pause-on-any-composer`. Sent from a composer that held the read:
    // carry it on from where it was held. A hand-paused read (`#554`) is not this: it stays held.
    if (typeof deps.resumeAfterSend === "function") deps.resumeAfterSend();
    // Do not call closeReply: its draft save would overwrite the fallback retained after a storage
    // failure. The captured request owns its text now; a newer reply draft must never be touched by
    // its eventual completion.
    replyState.target = null;
    // `#410 inline-reply-editor`. Sent from the stream, nothing moves but the box, which goes: the message
    // answered turns Done where it stands (`markAnsweredDone`), which says the reply went, and the reply
    // joins what Reply gathered under it as it lands. A reply that does not go says so where the reader
    // is, the outbox row that offers Retry being down at the column's foot (`reportColumnReply`).
    if (replyState.docked) {
      leaveDockedReply(String(target.id), { sent: true, quoted: replyState.quote !== null });
      // `#467 inline-send-in-place`. Its row takes the place the box has just left.
      // `#1251 scroll-single-owner`: that redraw draws every row in the undocked state
      // (the docked margins go, and bodies rewrap taller), which moves the reader's row
      // by everything that regrew above it — held by the owner, as the browser's scroll
      // anchoring used to hold it silently.
      deps.inColumn(replyState.column, () => {
        const mark = deps.captureScroll();
        deps.renderOutgoingEverywhere();
        deps.restoreScroll(mark);
      });
    }
    await completion;
  }

  const columnPane = (column: ReplyColumnLike) => (column === deps.columns.side ? deps.sidePane : deps.channelPane);


  /** The lists Reply opens its box in, by their ids. */
  const REPLY_LISTS = ["discord-log", "side-log", "pinned-log", "side-pinned-log", "side-cards"];

  /** The keys' list the reply open in the stream is in: the right column's, over its thread or its cards. */
  function replyPane(): { scroller(): HTMLElement; head(): number; foot(): number } {
    return listPane(deps.leftEl("reply-compose")) as { scroller(): HTMLElement; head(): number; foot(): number };
  }

  /** The keys' list `node` is in: the right column's where it is inside its scroller, else the left's. */
  function listPane(node: HTMLElement): unknown {
    return deps.nodeWithin(deps.leftEl("side-scroll"), node) ? deps.sidePane : deps.channelPane;
  }

  /**
   * Whether the browser draws a box under its row by anchor positioning, which is what puts the reply's box
   * in the middle of the stream. Without it (or with no row drawn to put it under) the box is drawn at the
   * list's foot, where the column's own box was, and the list is not moved to show it: moving the reader
   * to the foot of the list is the jump this does without. Asked of the stylesheet's own feature query, as
   * `FIELD_SIZING` asks; the page reads no user agent.
   */
  let anchorsKnown: boolean | undefined;
  function anchorsSupported(): boolean {
    if (anchorsKnown === undefined) {
      anchorsKnown = Boolean(typeof window === "object" && window.CSS && typeof window.CSS.supports === "function" &&
        window.CSS.supports("anchor-name", "--a"));
    }
    return anchorsKnown;
  }

  /**
   * Whether the column the keys are working in holds the reply open in the stream: the column it was
   * opened in, or the one its box is drawn in, which differ for a row unpacked under the Threads view's
   * cards (`#407 unpack-row-parity`: its reply is the left column's, drawn in the right one's list).
   */
  function replyKeysHere(): boolean {
    return deps.columnWork.active() === replyState.column || (replyState.docked && deps.columnWork.active() === deps.paneColumn(replyPane()));
  }

  /** The list Reply was pressed on: the row's, where it is on one of the channel's lists; else the column's. */
  function replyListOf(from: Element | null): HTMLElement {
    const list = from && from.parentNode;
    if (list && REPLY_LISTS.includes(String((list as HTMLElement).id || ""))) return list as HTMLElement;
    return deps.el(deps.pinsView().only ? "pinned-log" : "discord-log");
  }

  /** The place in the stream for a reply opened on `list`: #side-reply in the right column, else #column-reply. */
  function replyMountFor(list: HTMLElement): HTMLElement {
    return deps.nodeWithin(deps.leftEl("side-column"), list) ? deps.leftEl("side-reply") : deps.leftEl("column-reply");
  }

  /** Whether `message` is the root of the thread the list on screen is: every row after it is its thread. */
  function rootOfOpenThread(message: ReplyMessageLike): boolean {
    if (deps.selection().view !== "thread" || !deps.selection().threadId) return false;
    const id = String(message.id);
    return id === deps.openThreadRootId() || id === String(deps.selection().threadId) ||
      (deps.threadOf(message) === String(deps.selection().threadId) && (message.thread as { is_root?: boolean } | null)?.is_root === true);
  }

  /** Whether `message` heads a thread with replies: on Main's root, Reply gathers them under it. */
  function headsAnsweredThread(message: ReplyMessageLike): boolean {
    const thread = deps.providerFacts.threading() ? deps.threadOf(message) : null;
    if (thread === null || (message.thread as { is_root?: boolean } | null)?.is_root !== true) return false;
    const said = deps.threadReplies(thread, message).count;
    return (typeof said === "number" && said > 0) ||
      deps.channelStore.current().messages.some((held) => deps.threadOf(held) === thread && String(held.id) !== String(message.id));
  }

  /**
   * Gather the replies of the message being answered under it in `list`, by the gathering All's N replies
   * makes (`#215 reply-coalesce`), in Main and a thread as well (`gathered.byReply`), and on a thread's
   * root in Main its thread's replies with them (`gathered.thread`). Says whether it did: not where they
   * are gathered already, where none is drawn, while a filter chooses rows (which puts a gathering back),
   * in the Pinned filter or under the cards, nor for a thread's own root, its whole thread being under it.
   *
   * @param {HTMLElement} list
   */
  function gatherForReply(list: HTMLElement): boolean {
    if (!replyState.target) return false;
    const id = String(replyState.target.id);
    // What a sent reply left gathered is put back by the next Reply, as N replies on another message puts
    // the first back: one gathering at a time.
    const priorGathered = deps.gatherState().gathered;
    if (priorGathered && priorGathered.byReply && priorGathered.parent !== id) deps.inColumn(priorGathered.column || deps.columnWork.active(), deps.putRepliesBack);
    if (list !== deps.el("discord-log") || deps.rowsChosen()) return false;
    if (deps.gatheredParent() === id) return false;
    if (rootOfOpenThread(replyState.target)) return false;
    // Not where the right column shows that thread already: it would be drawn twice side by side, as N
    // replies on a root in two deps.columns declines to (`toggleGathered`).
    const shownRight = deps.layoutShown.columns() && !deps.columnWork.side() && deps.columns.side.mode === "thread"
      ? deps.inColumn(deps.columns.side, () => String(deps.selection().threadId || "")) : "";
    const own = deps.selection().view === "main" && headsAnsweredThread(replyState.target) ? deps.threadOf(replyState.target) : null;
    const thread = own !== null && own !== shownRight ? own : null;
    if (thread === null && deps.gatherReport(id).gathered === 0) return false;
    deps.gatherState().gathered = { parent: id, context: deps.channelContextKey(), byReply: true, thread, column: deps.columnWork.active() };
    deps.renderChannelRows();
    deps.renderScrollTools();
    return true;
  }

  /**
   * The row of `list` the box is drawn under: the last drawn row of the message's replies gathered under
   * it — a thread's root's whole thread, across the window or on the right; a root's block under its card
   * — or the message's own row. Null where its row is not drawn: a filter hides it, or the list no longer
   * holds it.
   *
   * @param {HTMLElement} list
   */
  function inlineReplyAnchor(list: HTMLElement): HTMLElement | null {
    return replyState.target ? anchorUnder(list, String(replyState.target.id), replyState.target) : null;
  }

  /**
   * The row of `list` a box answering message `id` (`message`, else its copy on the row) is drawn under,
   * by `inlineReplyAnchor`'s rule: the last drawn row of what is gathered under it, or its own row. Null
   * where its row is not drawn.
   *
   * @param {HTMLElement} list
   * @param {string} id
   * @param {any} [message]
   */
  function anchorUnder(list: HTMLElement, id: string, message: ReplyMessageLike | null = null): HTMLElement | null {
    const rows = /** @type {HTMLElement[]} */ ([...list.children]);
    const own = rows.find((row) => deps.idsOf(row).includes(id));
    if (!own || !deps.rowShown(own as HTMLElement)) return null;
    const answered = message || deps.rowMessages(own).find((held) => String(held.id) === id) || null;
    const after = rows.slice(rows.indexOf(own) + 1);
    let last = own as HTMLElement;
    const block = own.getAttribute("data-unpack-thread");
    let under: (row: Element) => boolean;
    if (block !== null) {
      under = (row) => own.hasAttribute("data-root-child") && row.getAttribute("data-unpack-thread") === block;
    } else if (list === deps.el("discord-log") && answered && rootOfOpenThread(answered)) {
      under = () => true;
    } else {
      const replies = deps.repliesTo(id, rows.flatMap(deps.rowMessages));
      under = (row) => deps.idsOf(row).length > 0 && deps.idsOf(row).every((one) => replies.has(one));
    }
    for (const row of after) {
      if (!under(row)) break;
      if (deps.rowShown(row as HTMLElement)) last = row as HTMLElement;
    }
    return last;
  }

  /**
   * Draw the reply open in the stream under its row (`inlineReplyAnchor`): that row is named the anchor
   * web/voice.css draws the box under, and keeps room under itself as tall as the box, so the rows after
   * it move down by the box and no more. With no row to draw it under, the box is drawn in the list's flow
   * at its foot (no `data-anchored`). Run as the box opens and closes and after every pass that can
   * rebuild or move the rows; the room again whenever the box changes height (`fitInlineRoom`).
   */
  function placeInlineReply(): void {
    const list = replyState.docked && replyState.list && replyState.list.parentNode ? replyState.list : null;
    const anchor = list ? deps.inColumn(replyState.column, () => inlineReplyAnchor(list)) : null;
    if (replyState.anchor !== anchor && replyState.anchor !== null) {
      replyState.anchor.removeAttribute("data-inline-reply");
      replyState.anchor.style.removeProperty("--inline-reply-room");
    }
    replyState.anchor = anchor;
    if (list === null) return;
    const mount = replyMountFor(list);
    if (anchor !== null && !anchor.hasAttribute("data-inline-reply")) anchor.setAttribute("data-inline-reply", "");
    if (mount.hasAttribute("data-anchored") !== (anchor !== null)) mount.toggleAttribute("data-anchored", anchor !== null);
    fitInlineRoom();
    // A box handed back to the stream when it fit under its row stands at the foot
    // again where a resize has since carried it below the foot (the keyboard
    // rising under a docked Discuss sheet, say): the dock is re-checked where
    // the box is stood again after the scroller's height changed, not only where
    // it opens. Content growing under the box (a message arriving) leaves the
    // box in the stream for the reader's scroll, as it always has (`#2119`).
    if (!footDock && replyState.target && handBackClientHeight !== null
      && (listPane(list) as { scroller(): HTMLElement }).scroller().clientHeight !== handBackClientHeight) {
      dockAtFootIfBelow(list, String(replyState.target.id));
    }
    // `#467 inline-send-in-place`. A reply's row drawn where the box now is goes to the foot, and back.
    placeRowsInPlaceAgain();
  }

  /** Draw the deps.outbox's rows again in every column where any was sent from the box in the stream. */
  function placeRowsInPlaceAgain(): void {
    for (const entry of deps.outbox.values()) {
      if (entry.inPlace) {
        deps.eachColumn(() => deps.renderOutgoingMessages());
        return;
      }
    }
  }

  /** The room under the anchor row: the height of the box drawn there, in px. */
  function fitInlineRoom(): void {
    if (replyState.anchor === null || !replyState.list) return;
    const room = `${Math.ceil(replyMountFor(replyState.list).getBoundingClientRect().height || 0)}px`;
    if (replyState.anchor.style.getPropertyValue("--inline-reply-room") !== room) replyState.anchor.style.setProperty("--inline-reply-room", room);
    // A box stood at the foot is stood again with its new height in the same pass
    // (`#2063`), not a watcher later: its buttons never stand a frame from drawn.
    if (footDock) footDock.place();
  }

  /**
   * Open the reply's box in the stream of the column being worked on (`replyState.column`), on the list `from`
   * is a row of: the message's replies gathered under it, the box under them, the column's own box hidden,
   * and the message where it was on the screen. See the section note.
   *
   * @param {HTMLElement | null} from
   */
  function dockReply(from: Element | null): void {
    // A reply opening stands the list again: room kept from a put-down goes first,
    // before the answered row's place is taken (`#2119`).
    collapseCloseSpacer();
    const list = replyListOf(from);
    const id = String(replyState.target?.id);
    const top = from && from.parentNode && deps.shownNode(from) ? from.getBoundingClientRect().top : NaN;
    replyState.list = list;
    replyState.docked = true;
    // `#2428 vibe-talk-reply-open-local-instant`: the box first, its replies gathered after. The
    // gathering redraws the whole list (`renderChannelRows`, every row's arrows measured): on a long
    // channel that took 0.6 s before the box could show. So the box opens under its row in this
    // pass, and the gathering follows once that frame is painted (`gatherAfterOpen`).
    replyState.gathered = false;
    // The message where it was.
    holdRowAt(listPane(list as HTMLElement) as { scroller(): HTMLElement }, list as HTMLElement, id, top);
    const mount = replyMountFor(list);
    (list.parentNode as HTMLElement).append(mount);
    mount.append(deps.leftEl("reply-compose"));
    mount.hidden = false;
    // `#2283 vibe-talk-root-has-rules`. A reply open in the stream, on the frame beside
    // the mount's own `hidden`, for the status pill's raise.
    try {
      deps.leftEl("frame-body").setAttribute("data-reply-open", "");
    } catch {
      // A host without the frame keeps the mount's own drawing.
    }
    // One box on the page: the columns' own boxes, both, while the reply's is open.
    for (const id of ["channel-composer", "side-composer"]) deps.leftEl(id).hidden = true;
    renderReplyingMarks();
    deps.markCardBesideReply();
    // `#304 back-gesture-in-app`. A reply open in the stream is a level of its own.
    deps.scheduleBackSync();
    placeInlineReply();
    // `#2395 vibe-talk-reply-box-covers-last-card`: held AGAIN, now that the column's own box is
    // hidden and the reply's box stands in the stream under the row. Hiding the column's box grows
    // the list's frame, and at the list's end the browser's clamp put every row that much lower;
    // the room the reply's box keeps under its row is what lets this hold put it back.
    holdRowAt(listPane(list as HTMLElement) as { scroller(): HTMLElement }, list as HTMLElement, id, top);
    dockAtFootIfBelow(list as HTMLElement, id);
  }

  /**
   * `#2063 vibe-talk-quote-reply-view-stability`. The post being answered stays pixel-still:
   * opening the box never scrolls the list. Where the box drawn under its row would sit below
   * the foot of the column, it is docked to that foot instead (an overlay at the foot, the
   * rows exactly where they were) until the reader scrolls, which hands the box back to its
   * row. Only for a box drawn under its row: one at the list's foot needs no dock. Asked again
   * once the replies are gathered (`#2428`), which move the box down by their height.
   */
  function dockAtFootIfBelow(list: HTMLElement, id: string): void {
    if (!anchorsSupported() || replyState.anchor === null || footDock) return;
    const mount = replyMountFor(list);
    const pane = replyPane();
    if (mount.getBoundingClientRect().bottom > pane.foot()) {
      // `#2395`: the gap the box keeps under its row in the stream, measured before it is docked.
      const row = deps.rowIn(list, id);
      answeredGap = row && deps.shownNode(row) ? Math.max(0, mount.getBoundingClientRect().top - row.getBoundingClientRect().bottom) : 0;
      // `#2119 vibe-talk-quote-reply-dock-keeps-post-visible`: a Quote reply's dock is capped at
      // the quoted post's last line, with the gap the box keeps under the row it is drawn under
      // (the anchor row's foot to the box's head, as the stream draws it) left above the box too.
      const anchor = replyState.anchor;
      const gap = anchor && deps.shownNode(anchor)
        ? Math.max(0, mount.getBoundingClientRect().top - anchor.getBoundingClientRect().bottom) : 0;
      dockReplyAtFoot(mount, pane, replyState.quote ? { list, id, gap } : null);
    }
  }

  /**
   * `#2428 vibe-talk-reply-open-local-instant`. The owner, 2026-11-27: "Pressing reply and popping
   * open the reply window should be 100% LOCAL AND INSTANT." The message's replies are gathered under
   * it (`gatherForReply`) only after the frame that shows the box: two animation frames, so the box
   * is painted first. The row answered stays where it is (held again), and the box moves under the
   * gathered replies (`placeInlineReply`). Nothing is done if the reply was put down or moved to
   * another message in between. A host with no frames (the page's unit tests) gathers at once.
   */
  function gatherAfterOpen(list: HTMLElement, id: string): void {
    const gather = (): void => {
      if (!replyState.docked || replyState.list !== list || String(replyState.target?.id) !== id) return;
      const row = deps.rowIn(list, id);
      const top = row && deps.shownNode(row) ? row.getBoundingClientRect().top : NaN;
      if (!gatherForReply(list)) return;
      replyState.gathered = true;
      holdRowAt(listPane(list) as { scroller(): HTMLElement }, list, id, top);
      renderReplyingMarks();
      deps.markCardBesideReply();
      placeInlineReply();
      // The box now stands under the gathered replies: docked at the foot where that put it below
      // it, and the row kept clear of it (`#2395`), as the open does for a box drawn under its row.
      holdRowAt(listPane(list) as { scroller(): HTMLElement }, list, id, top);
      dockAtFootIfBelow(list, id);
      if (!replyState.quote && footDock) keepAnsweredRowClear(list, id, footDock.mount, replyPane());
    };
    if (typeof requestAnimationFrame !== "function") {
      gather();
      return;
    }
    requestAnimationFrame(() => requestAnimationFrame(gather));
  }

  /**
   * `#2395 vibe-talk-reply-box-covers-last-card`. The owner, 2026-11-27: "clicking reply on a main
   * channel message ... put me in the reply box but with bad scroll so my reply box is COVERING half
   * of the message I was replying too". The box docked at the foot (`dockReplyAtFoot`) stood over
   * the very row it answers whenever that row ended less than a box's height above the foot: the
   * last card, read anywhere short of the list's very end. So, at the moment Reply opens (the
   * reader's own act), ONE move: the list goes up by exactly what the box would cover, the row's
   * foot just above the box, and the box goes back under its row. A row taller than the room above
   * the box is not moved at all (`#2063`: it could not be shown whole, and a long post being quoted
   * stays pixel-still). Where the box covers nothing, nothing moves (`#2063` stands).
   */
  function keepAnsweredRowClear(list: HTMLElement, id: string, mount: HTMLElement,
    pane: { scroller(): HTMLElement; head(): number; foot(): number }): void {
    const found = deps.rowIn(list, id);
    if (!found || !deps.shownNode(found)) return;
    const row = found.getBoundingClientRect();
    // Where the docked box's head stands at its opened height: its foot is the pane's foot.
    const boxTop = pane.foot() - mount.getBoundingClientRect().height;
    const covered = row.bottom + answeredGap - boxTop;
    if (covered <= 0.5) return;
    if (row.top - covered >= pane.head() - 0.5) {
      deps.nudge(pane.scroller(), covered);
      // Lifted the whole overlap, the box now stands exactly where its row puts it: handed back to
      // the row, it can never stand over it, whatever comes up at the foot after (the scroll tools).
      releaseFootDock();
      return;
    }
    // A row taller than the room above the box cannot be shown whole however the list moves, and is
    // not moved for its body. But its top (its header and first lines), on screen before Reply,
    // stays on screen above the box: the list goes up by what the box would cover of that top, never
    // past the head; a top already clear of the box is not moved (liaison 1068).
    if (row.top < pane.head() - 0.5) return;
    const topCovered = answeredTopFoot(found, row) + answeredGap - boxTop;
    if (topCovered <= 0.5) return;
    const lift = Math.min(topCovered, row.top - pane.head());
    if (lift > 0.5) deps.nudge(pane.scroller(), lift);
  }

  /**
   * `#2395`: where the answered row's top ends, in viewport px: its header and its first two lines
   * (the body's own line height), or the whole row where it is shorter than that.
   */
  function answeredTopFoot(found: HTMLElement, row: DOMRect): number {
    const meta = typeof found.querySelector === "function" ? found.querySelector(".meta") as HTMLElement | null : null;
    const head = meta && meta.getClientRects().length ? meta.getBoundingClientRect().bottom : row.top;
    const style = typeof getComputedStyle === "function" ? getComputedStyle(found) : null;
    const line = style ? Number.parseFloat(style.lineHeight) : Number.NaN;
    const lines = Number.isFinite(line) && line > 0 ? line : Number.parseFloat(style ? style.fontSize : "") * 1.4 || 20;
    return Math.min(row.bottom, head + 2 * lines);
  }


  /**
   * `#2395`: the room the reply's box keeps between it and the row it answers when it stands in the
   * stream, in CSS px, measured as the box is docked: what a docked box leaves above it too.
   */
  let answeredGap = 0;

  /**
   * The reply's box held at the foot of its column (`dockReply`, `#2063`): the mount it stands
   * in, the scroller whose next scroll releases it, and the listeners that keep its place.
   * Null while the box stands under its row as usual.
   */
  let footDock: { mount: HTMLElement; scroller: HTMLElement; release: () => void; place: (fromScroll?: boolean) => void; watcher?: ResizeObserver | null; onScroll?: () => void; onResize?: () => void } | null = null;

  /** The scroller's height where the box was last handed back (`#2119`): a resize since then re-checks the dock. */
  let handBackClientHeight: number | null = null;

  /**
   * Scroll room kept under a list after a reply put down at its foot (`#2119`): closing
   * the box takes its room out of the stream, and at the foot the scroll clamp would
   * carry the answered post down by that room. The room stays as list padding instead,
   * the post where it was, until the reader has scrolled up far enough that taking it
   * away moves nothing, or a reply opens again.
   */
  let closeSpacer: { list: HTMLElement; scroller: HTMLElement; added: number; baseInline: string; basePx: number; onScroll: () => void } | null = null;

  /** Take the close spacer away, moving nothing where the scroll allows it. */
  function collapseCloseSpacer(): void {
    if (!closeSpacer) return;
    const { list, scroller, baseInline, onScroll } = closeSpacer;
    closeSpacer = null;
    if (typeof scroller.removeEventListener === "function") scroller.removeEventListener("scroll", onScroll);
    if (baseInline) list.style.paddingBottom = baseInline;
    else list.style.removeProperty("padding-bottom");
  }

  /** Keep `needed` px of scroll room under `list` (see `closeSpacer`). */
  function keepCloseSpacer(list: HTMLElement, scroller: HTMLElement, needed: number): void {
    if (closeSpacer && closeSpacer.list !== list) collapseCloseSpacer();
    if (!closeSpacer) {
      const onScroll = (): void => {
        if (!closeSpacer) return;
        // Scrolled up past the kept room: taking it away clamps nothing.
        if (scroller.scrollTop <= scroller.scrollHeight - closeSpacer.added - scroller.clientHeight + 0.5) collapseCloseSpacer();
      };
      const style = typeof getComputedStyle === "function" ? getComputedStyle(list) : null;
      closeSpacer = {
        list, scroller, added: 0, baseInline: list.style.paddingBottom,
        basePx: style ? Number.parseFloat(style.paddingBottom) || 0 : 0, onScroll,
      };
      if (typeof scroller.addEventListener === "function") scroller.addEventListener("scroll", onScroll, { passive: true });
    }
    closeSpacer.added += needed;
    list.style.paddingBottom = `${closeSpacer.basePx + closeSpacer.added}px`;
  }

  /**
   * `#2119 vibe-talk-quote-reply-dock-keeps-post-visible`: the writing area's least height in a
   * capped quote box, in px: three lines at the field's own line height, with its padding and
   * borders, measured as the tall-row reckoning measures a row (`answeredTopFoot`).
   */
  function quoteFieldMinimum(field: HTMLElement): number {
    const style = typeof getComputedStyle === "function" ? getComputedStyle(field) : null;
    const line = style ? Number.parseFloat(style.lineHeight) : Number.NaN;
    const lines = Number.isFinite(line) && line > 0 ? line : Number.parseFloat(style ? style.fontSize : "") * 1.4 || 20;
    const pad = style ? (Number.parseFloat(style.paddingTop) || 0) + (Number.parseFloat(style.paddingBottom) || 0) : 0;
    const borders = style ? (Number.parseFloat(style.borderTopWidth) || 0) + (Number.parseFloat(style.borderBottomWidth) || 0) : 0;
    return Math.ceil(3 * lines + pad + borders);
  }

  /** Stand `mount` at the foot of `pane`, over the rows, their place untouched (`#2063`). The
   * box keeps the room kept for it under its row and is stood at the foot by its own `top`
   * (out of flow, so no row, spacer or scroll position moves, and presses land on it as
   * drawn), until the box under its row would stand inside the foot itself. A Quote reply's
   * box (`quoted`) is capped at the quoted post's last line (`#2119`): it is never stood
   * higher than that line, its writing area shrinks to the room below the post, and only
   * where even the least box (its fixed parts plus three lines) cannot fit below the post
   * does the list move, once, by exactly the shortfall, at the reader's own act of opening
   * or resizing — never under the reader's scroll, which the cap follows instead. */
  function dockReplyAtFoot(mount: HTMLElement, pane: { scroller(): HTMLElement; head(): number; foot(): number },
    quoted: { list: HTMLElement; id: string; gap: number } | null = null): void {
    releaseFootDock();
    const scroller = pane.scroller();
    /** How far the box stands above its anchored place, in px (never positive). */
    let lift = 0;
    /** The writing area's height cap last stood (`#2119`), or null where none stands. */
    let cappedField: number | null = null;
    const place = (fromScroll = false): void => {
      if (!footDock) return;
      // `#2119`: where the box's head may stand highest: the pane's head, and for a Quote
      // reply the quoted post's last line with the box's stream gap under it, re-measured
      // at every standing so a scroll, a gather or a resize is followed, not fought. A
      // quoted row not drawn is not on screen to be covered: the head cap alone stands.
      const quotedFloor = (): { floor: number; shown: boolean } => {
        if (!quoted) return { floor: pane.head(), shown: false };
        const row = deps.rowIn(quoted.list, quoted.id);
        if (!row || !deps.shownNode(row)) return { floor: pane.head(), shown: false };
        // The post's last line is the cap, wherever it stands: clamping it to the
        // pane's head would stand the box's foot below the band where the band is
        // shorter than the box (the keyboard up under a docked Discuss sheet),
        // its buttons under the sheet. The shortfall move below carries the post
        // up instead, its last lines above the box (`#2119`).
        return { floor: row.getBoundingClientRect().bottom + quoted.gap, shown: true };
      };
      let { floor, shown } = quotedFloor();
      if (quoted) {
        // The writing area inside this mount, found in the mount itself: a standing from
        // a resize listener runs outside the reply's column, where a column-scoped
        // lookup could name the other column's box.
        const found = typeof mount.querySelector === "function" ? mount.querySelector("#reply-text") : null;
        const field = (found || deps.el("reply-text")) as HTMLElement;
        const chrome = mount.getBoundingClientRect().height - field.getBoundingClientRect().height;
        const minimum = chrome + quoteFieldMinimum(field);
        // The standing settles in this one pass: the box shrinks to the room below
        // the post rather than covering it (its writing area takes what the room
        // leaves over the box's fixed parts and scrolls inside itself, its least
        // height lowered with the cap so it can stand below its usual three lines
        // only where the room leaves no more), and where the least box cannot fit
        // below the quoted post's last line the list goes up by exactly the
        // shortfall, the post's last lines above the box. The cap's shrink can
        // clamp the scroll back, which reopens the shortfall, so cap and move
        // repeat until the floor stands: one painted move, not two (`#2119`).
        for (let pass = 0; pass < 3; pass++) {
          const desired = Math.max(0, Math.floor(pane.foot() - floor - chrome));
          if (cappedField === null || Math.abs(desired - cappedField) >= 1) {
            const style = typeof getComputedStyle === "function" ? getComputedStyle(field) : null;
            const baseMin = style ? Number.parseFloat(style.minHeight) : Number.NaN;
            const least = Number.isFinite(baseMin) ? baseMin : field.getBoundingClientRect().height;
            field.style.maxHeight = `${desired}px`;
            field.style.minHeight = `${Math.min(least, desired)}px`;
            cappedField = desired;
          }
          ({ floor, shown } = quotedFloor());
          if (fromScroll || !shown || pane.foot() - floor >= minimum - 0.5) break;
          deps.nudge(pane.scroller(), minimum - (pane.foot() - floor));
          ({ floor, shown } = quotedFloor());
        }
        mount.setAttribute("data-quote-capped", "");
      }
      const rect = mount.getBoundingClientRect();
      const anchoredTop = rect.top - lift;
      let next = lift + pane.foot() - rect.bottom;
      // Never stood above the floor either: the pane's head, or the quoted post's last
      // line (`#2119`). In a band too short for the box (a docked panel, a keyboard up)
      // its head stays clear of what floats there, and its foot is the reader's scroll
      // to reach, as before.
      if (anchoredTop + next < floor) next = floor - anchoredTop;
      // A sub-pixel settling of the rows around it is not a move: standing the box
      // again for one would put its buttons a frame away from where they were drawn.
      if (Math.abs(next - lift) < 1) return;
      const resolved = Number.parseFloat(getComputedStyle(mount).top);
      const base = Number.isFinite(resolved) ? resolved : mount.offsetTop;
      mount.style.top = `${Math.round(base + next - lift)}px`;
      lift = next;
    };
    const release = (): void => releaseFootDock();
    // A scroll the reader makes by hand is followed (the box stays at the foot) until the
    // box drawn under its row would stand inside the foot itself, which hands it back; a
    // scroll of the page's own (a keeper following the foot) never undocks it unseen.
    const onScroll = (): void => {
      if (!footDock) return;
      // The box drawn under its row at its natural height: a capped quote box's drawn
      // bottom stands at the foot by construction, so judging by it would hand the box
      // back on the dock's own shortfall nudge scroll. The cap's held-back height counts.
      let naturalBottom = mount.getBoundingClientRect().bottom - lift;
      if (quoted && cappedField !== null) {
        const found = typeof mount.querySelector === "function" ? mount.querySelector("#reply-text") : null;
        const field = (found || deps.el("reply-text")) as HTMLElement;
        // The height its words take uncapped, measured with the cap lifted for this
        // reading and put back in the same task: `scrollHeight` under
        // `field-sizing: content` reports the capped height, not the words'.
        const cappedHeight = field.getBoundingClientRect().height;
        const maxHeight = field.style.maxHeight;
        const minHeight = field.style.minHeight;
        field.style.maxHeight = "none";
        field.style.minHeight = "0px";
        const naturalHeight = field.getBoundingClientRect().height;
        field.style.maxHeight = maxHeight;
        field.style.minHeight = minHeight;
        naturalBottom += Math.max(0, naturalHeight - cappedHeight);
      }
      // Handed back only where the box would stand on the screen under its row: a
      // resize clamp can carry the row above the band for a scroll or two, and a
      // hand-back there leaves the box in the stream to be carried below the foot
      // (under a docked Discuss sheet, say) with nothing to dock it again.
      if (naturalBottom <= pane.foot() + 1 && naturalBottom > pane.head()) releaseFootDock();
      // Followed, never fought: a scroll-caused standing moves no list (`#2119`).
      else place(true);
    };
    const watcher = typeof ResizeObserver === "function" ? new ResizeObserver(() => place()) : null;
    footDock = { mount, scroller, release, place };
    mount.setAttribute("data-foot-docked", "");
    place();
    if (watcher) watcher.observe(mount);
    scroller.addEventListener("scroll", onScroll, { passive: true });
    footDock.onScroll = onScroll;
    // Stood again on a resize as an opening is stood (never as a scroll is followed,
    // `#2119`): the listener takes no scroll mark, so it is `place` called plainly.
    const onResize = (): void => place();
    window.addEventListener("resize", onResize);
    if (window.visualViewport) { window.visualViewport.addEventListener("resize", onResize); window.visualViewport.addEventListener("scroll", onResize); }
    footDock.onResize = onResize;
    footDock.watcher = watcher;
  }

  /** Hand a foot-docked box back to its row: its overlay place and listeners go (`#2063`). */
  function releaseFootDock(): void {
    if (!footDock) return;
    const { mount, scroller } = footDock;
    handBackClientHeight = scroller.clientHeight;
    const watcher = footDock.watcher;
    const onScroll = footDock.onScroll;
    const onResize = footDock.onResize;
    footDock = null;
    if (watcher) watcher.disconnect();
    if (onScroll) scroller.removeEventListener("scroll", onScroll);
    if (onResize) {
      window.removeEventListener("resize", onResize);
      if (window.visualViewport) { window.visualViewport.removeEventListener("resize", onResize); window.visualViewport.removeEventListener("scroll", onResize); }
    }
    mount.removeAttribute("data-foot-docked");
    mount.style.removeProperty("top");
    // `#2119`: a capped quote box handed back to its row stands at its natural height
    // again, and the room its row keeps under it follows in the same pass.
    if (mount.hasAttribute("data-quote-capped")) {
      mount.removeAttribute("data-quote-capped");
      const found = typeof mount.querySelector === "function" ? mount.querySelector("#reply-text") : null;
      const field = (found || deps.el("reply-text")) as HTMLElement;
      field.style.removeProperty("max-height");
      field.style.removeProperty("min-height");
      if (replyState.docked) fitInlineRoom();
    }
  }

  /** Scroll `pane` so that the row of `list` holding message `id` has its top at `top` again, where both are known. */
  function holdRowAt(pane: { scroller(): HTMLElement }, list: HTMLElement, id: string, top: number): void {
    const row = deps.rowIn(list, id);
    if (row && deps.shownNode(row) && Number.isFinite(top)) deps.nudge(pane.scroller(), row.getBoundingClientRect().top - top);
  }

  /**
   * Take the reply's box out of the stream: no reply is open after this, the column's own box is back, and
   * the message it answered is no longer edged.
   */
  function undockReply(): void {
    if (!replyState.docked) return;
    releaseFootDock();
    // Not open in the stream from here on, before the box moves: Chromium takes the focus off a box as it
    // leaves the column, and that is not the column going (`noteReplyFocusLeaving`).
    replyState.docked = false;
    replyState.focusTaken = false;
    for (const id of ["column-reply", "side-reply"]) deps.leftEl(id).hidden = true;
    try {
      deps.leftEl("frame-body").removeAttribute("data-reply-open");
    } catch {
      // A host without the frame keeps the mounts' own drawing.
    }
    // Home, out of sight: the left column's place, hidden.
    deps.leftEl("column-reply").append(deps.leftEl("reply-compose"));
    // The right column's place goes home from over the cards.
    deps.leftEl("side-pane").append(deps.leftEl("side-reply"));
    for (const id of ["channel-composer", "side-composer"]) deps.leftEl(id).hidden = false;
    placeInlineReply();
    replyState.list = null;
    renderReplyingMarks();
    deps.markCardBesideReply();
    deps.scheduleBackSync();
    // `#846 draft-chip-honest`. The box at the foot is back on screen, after a Send as after a put-down.
    renderDraftChip();
  }

  /**
   * The reply open in the stream of message `id` has been sent (`sent`) or put down: its box goes, the
   * column's own comes back, and what Reply gathered is put back unless it was sent, a sent reply joining
   * the stack where it lands. Nothing jumps (`restore`): a reply sent from the foot of the column leaves
   * the reader at its foot; otherwise the message answered, where it is on the screen, stays where it is,
   * or else the row the reader is on. The keys go to the column's list where they were in the box (`refocus`). The page
   * putting a reply away because the column changes under it asks for neither: the reader is going
   * elsewhere.
   *
   * @param {string} id
   * @param {{sent?: boolean, restore?: boolean, refocus?: boolean, quoted?: boolean}} [how]
   */
  function leaveDockedReply(id: string, how: { sent?: boolean; restore?: boolean; refocus?: boolean; quoted?: boolean } = {}): void {
    const { sent = false, restore = true, refocus = true, quoted = false } = how;
    const box = deps.leftEl("reply-compose");
    const held = document.activeElement;
    const inside = Boolean(held) && deps.nodeWithin(box, held);
    const pane = replyPane();
    const column = replyState.column;
    const list = replyState.list;
    const area = pane.scroller();
    // Sent from the foot of the list, the reader stays at its foot, where the reply lands; put down, the
    // message stays where it is, which leaves the reader where they are.
    const footed = restore && sent && deps.atBottom(area);
    const row = list ? deps.rowIn(list, id) : null;
    const rect = row && deps.shownNode(row) ? row.getBoundingClientRect() : null;
    // A Quote reply's post is held where it stands wherever it stands (`#2119`):
    // docked at the foot under a keyboard the post can stand above the band, and
    // holding the scroll's anchor row instead would carry the post by the room
    // and the scatter. Other replies hold the answered row only on screen, the
    // reader's own anchor otherwise.
    const top = rect && (quoted || (rect.bottom > pane.head() && rect.top < pane.foot())) ? rect.top : NaN;
    const mark = restore && !footed && !Number.isFinite(top) && pane === columnPane(column) ? deps.inColumn(column, deps.captureScroll) : null;
    const scatter = replyState.gathered && !sent;
    replyState.gathered = false;
    const scrollBefore = area.scrollTop;
    // The room the box stands in under its row, read before it goes: the scroll
    // shrink when it leaves can settle a frame after the redraw (a windowed list
    // re-measures), so the room itself, not the shrink measured now, sizes the
    // spacer below.
    const roomPx = replyState.anchor
      ? Number.parseFloat(replyState.anchor.style.getPropertyValue("--inline-reply-room")) || 0
      : 0;
    undockReply();
    deps.inColumn(column, () => {
      const settledGathered = deps.gatherState().gathered;
      if (scatter && settledGathered && settledGathered.byReply && settledGathered.parent === id) {
        if (restore) {
          deps.gatherState().gathered = null;
          deps.renderChannelRows();
          deps.renderScrollTools();
        } else deps.putRepliesBack();
      }
    });
    // At the foot, the box's room leaving the stream would clamp the scroll and
    // carry the answered post down: keep the room as list padding so the restore
    // below can stand the scroll where it was (`#2119`). The clamp can only take
    // the room and the stream gap around it, so the room plus a gap's slack is
    // kept; where the scroll has room to spare the spacer collapses on the next
    // scroll, having moved nothing. A Quote reply's post is the one held this
    // way: a plain reply put down at the foot leaves the stream as it always
    // has, its room closing under the answered row rather than standing as a
    // blank band between the newest row and the outbox.
    if (restore && !footed && quoted && list && roomPx > 0.5) {
      const needed = scrollBefore + area.clientHeight - area.scrollHeight;
      if (needed > 0.5 || scrollBefore >= area.scrollHeight - area.clientHeight - roomPx) {
        keepCloseSpacer(list, area, Math.ceil(roomPx) + 16);
      }
    }
    if (footed) deps.followFoot(area);
    else if (restore && list && Number.isFinite(top)) holdRowAt(pane, list, id, top);
    else if (mark) deps.inColumn(column, () => deps.restoreScroll(mark));
    if (refocus && (inside || deps.focusLost())) deps.focusList(pane);
  }

  /**
   * How many destinations are holding a waiting reply right now (`#3359` review). A boolean
   * wasn't reentrant: navigation held the reply through its whole arrival, but entering two
   * columns restores the remembered side thread through the shared selection, and that
   * destination asked anyway, so the place the arrival was actually going to — another side
   * thread, or the cards — put the docked reply away. The count lives here, with the reply
   * itself, rather than a "keep" threaded through every layout call that might nest.
   */
  let replyHolds = 0;

  /**
   * Run `act`, one destination's transition, with a waiting reply held through the whole of it.
   * Only the outermost hold asks, once its place stands, and the finally gives a direct
   * destination the exception safety navigation's arrival already had: a refused layout, a
   * thread with nothing to draw yet and a throw on the way each leave the reply ready, while a
   * view chosen outright has already put it down. A docked reply a layout puts away inside the
   * scope (`leaveColumns`) waits under the same count, so no preliminary step can dock it
   * either. The ask carries `emptyBoxLetsGo`, as every destination's ask did.
   */
  function holdingPendingReply<T>(act: () => T): T {
    replyHolds += 1;
    if (replyState.pending) replyState.pending.ready = false;
    try {
      return act();
    } finally {
      replyHolds -= 1;
      if (replyHolds === 0) {
        reopenPendingReply({ emptyBoxLetsGo: true, destinationDrawn: true });
        // Still waiting: this was the at-once ask a suppressed layout
        // hand-off left to the scope, so a reply a later redraw opens
        // leaves the keys where the reader has them by then.
        if (replyState.pending) replyState.pending.typing = false;
      }
    }
  }

  /**
   * Open again the reply put away when its list went (`replyState.pending`), as soon as its message is drawn on a
   * list in sight, and only there: the left column's, or the right one's where it is up. In the stream as Reply opens it,
   * words, quote and route and all being the message's draft. The focus goes back into the box only where
   * it was there when the list went and this follows at once; a reply reopened later, its message drawn
   * again when the reader came back to it, leaves the keys where the reader has them. Run after every
   * redraw of a list while one waits, and by the layout two deps.columns went to once it is drawn.
   */
  function reopenPendingReply(options: { emptyBoxLetsGo?: boolean; destinationDrawn?: boolean } = {}): boolean {
    // A hold standing suppresses every ask inside it, redraws and nested
    // destinations alike (`#3359` review): the outermost destination asks
    // as its scope ends. False says so, for the layout hand-off that would
    // otherwise spend the reply's typing on an ask that never ran.
    if (replyHolds > 0) return false;
    // `#3359` review: a destination that has drawn makes a reply kept
    // waiting through its transition ready again, as a layout hand-off
    // does (`leaveColumns`). Until then no redraw on the way may ask:
    // leaving the thread list redraws Main in sight before the thread
    // is shown, and that transient ask docked the reply there, where
    // the thread then put it away for good.
    if (options.destinationDrawn && replyState.pending) replyState.pending.ready = true;
    const pendingNow = replyState.pending;
    if (pendingNow === null || !pendingNow.ready || replyState.docked || deps.screens.screen() !== "main" || deps.screens.view() !== "discord") return true;
    // Not under a reader writing in a box: the box would go from under their hands. A later redraw asks again.
    // `#3359` review: a transition the reader made — closing Transcripts, a layout settling —
    // is the one exception, and it decides here rather than at the caller, because only this
    // pass knows whether a list in sight draws the message at all. Blurring in
    // `closeTranscripts` before asking took the keys out of a box still in sight for a reply
    // with nowhere to go (Main channel off, a filter, a narrowed page), and it named every
    // composer, Discuss's follow-up and the quick reply included, neither of which a
    // returning reply hides.
    const held = document.activeElement;
    const heldBox = deps.isComposer(held) && held !== deps.leftEl("reply-text") ? held : null;
    if (heldBox && !options.emptyBoxLetsGo) return true;
    const pending = replyState.pending as { id: string; typing: boolean };
    const { id, typing } = pending;
    /** @type {Array<{column: any, list: () => HTMLElement}>} */
    const lists = [{ column: deps.columns.main, list: () => deps.el(deps.pinsView().only ? "pinned-log" : "discord-log") }];
    if (deps.sideColumnUp()) lists.push({ column: deps.columns.side, list: () => deps.leftEl(deps.columns.side.mode === "thread" ? "side-log" : "side-cards") });
    // `#3359`: a list in sight, and no other list behind it. `hidden`
    // alone counted Main behind the thread list and the cards under
    // Transcripts alike, since the stylesheet covers both with
    // visibility, so a window narrowed out of two columns handed its
    // reply to a list nobody could see — ahead of the cards in sight
    // where the list stood alone, and under a day it hid both columns'
    // boxes for a reply that couldn't take the focus. Preferring the
    // list in sight wasn't the whole of it either: with Main channel
    // off the cards don't draw a lone Main message, and a fallback to
    // the drawn list behind them reopened the reply in covered Main
    // just the same, Ctrl+S then aiming at a box nobody can see. So the
    // reply waits until a list in sight draws its message — closing
    // Transcripts asks again (`closeTranscripts`), and turning Main
    // channel on or bringing two columns back redraws a list that does.
    for (const { column, list } of lists.filter((one) => deps.inColumn(one.column, () => deps.channelInSight()))) {
      const row = deps.inColumn(column, () => {
        const shown = list();
        return shown && deps.shownNode(shown) ? deps.rowIn(shown, id) : null;
      });
      if (!row || !deps.shownNode(row)) continue;
      if (heldBox) {
        // The reply will really hide a channel or side box, so an empty one of those
        // lets go — Escape from Transcripts' foot, or from the list's, is exactly how
        // a reader gets here. Words still holding the keys keep the box, and so does
        // any other composer: a box the reader already left is not held, though, so
        // a second Escape returns the reply over its kept draft.
        const columnBox = heldBox === deps.leftEl("channel-compose-text")
          || heldBox === deps.leftEl("side-compose-text");
        if (!columnBox || String((heldBox as HTMLTextAreaElement).value || "") !== "") return true;
        (heldBox as HTMLElement).blur();
      }
      replyState.pending = null;
      deps.inColumn(column, () => openReply(deps.rowMessages(row), row, "", typing));
      return true;
    }
    return true;
  }

  /**
   * The reply's box, or something in it, has lost the focus. `#314 reply-focus-flake`.
   *
   * A WINDOW NARROWED UNDER A REPLY OPEN IN A COLUMN CAN TAKE THE FOCUS OFF ITS BOX BEFORE THE PAGE HANDS IT
   * ON. The page decides one column or two at the frame after a resize (`renderColumns`), and opens the reply
   * again in the stream then, with the focus if the box had it (`leaveColumns`, `reopenPendingReply`). But
   * Chromium, once it has laid the narrower window out without the right column, takes the focus off a box it
   * no longer draws, in a task of its own, which a slow frame lets come first. The hand-off then found the
   * focus nowhere and gave the keys to the list: the reader, mid-sentence, was out of the box. The browser
   * check of the reply in a column met it now and then on a loaded host; a reader would on a busy machine.
   *
   * So it is noted here: the focus leaving the box for nothing while the box is open in a column that is no
   * longer drawn is the browser's doing, and the hand-off gives it back while nothing else has taken it. Left
   * for another element, or for nothing while the box is still drawn (a click on what takes no focus, another
   * window), it was the reader's, and is not.
   *
   * @param {FocusEvent} event
   */
  function noteReplyFocusLeaving(event: FocusEvent): void {
    const box = deps.el("reply-compose");
    replyState.focusTaken = replyState.docked && !(event && event.relatedTarget) &&
      typeof box.getClientRects === "function" && box.getClientRects().length === 0;
  }

  /**
   * Put away a reply open in a column whose list is about to show something else, its words kept as a
   * draft. Nothing is restored, and the keys are left where they are: the reader is going elsewhere.
   * A reply still waiting for a list in sight goes with it (`#3359` review): leaving the channel
   * for Voice, Documents or another channel put a docked reply down for good and left a waiting
   * one to be revived by a poll, or by turning Main channel on, after a trip it never took.
   */
  function putDockedReplyAway(): void {
    replyState.pending = null;
    if (replyState.docked) closeReply({ restore: false, refocus: false });
  }

  /**
   * Edge the row answered by a reply open in a column, in that column, and no other row anywhere: on
   * opening, on closing, and as each row is drawn (`markReplying`).
   */
  function renderReplyingMarks(): void {
    /** @type {HTMLElement[]} */
    const rows = [];
    for (const held of deps.channelContexts.values()) rows.push(...(held.rows || []));
    for (const row of rows) markReplying(row as HTMLElement, false);
    for (const column of [deps.columns.main, deps.columns.side]) {
      deps.inColumn(column, () => {
        for (const row of [...deps.el("discord-log").children, ...deps.el("pinned-log").children]) {
          const first = deps.rowMessages(/** @type {HTMLElement} */ (row))[0];
          markReplying((row as HTMLElement), Boolean(first) && replyingTo(first as ReplyMessageLike));
        }
      });
    }
  }

  /** Whether `message` is the one a reply open in the column being worked on answers. */
  function replyingTo(message: ReplyMessageLike): boolean {
    return replyState.docked && replyState.target !== null && deps.columnWork.active() === replyState.column &&
      String(/** @type {any} */ (message).id) === String(/** @type {any} */ (replyState.target).id);
  }

  /** Edge `row` as the message being answered, or not. */
  function markReplying(row: HTMLElement, on: boolean): void {
    if (row.hasAttribute("data-replying") !== on) row.toggleAttribute("data-replying", on);
  }

  /**
   * The reply open in the stream follows the store, as the heading over an open thread does. A read that
   * places a message the stream left unplaced settles where its reply goes — the note under the box and
   * the new-thread choice say so at once. Called with every redraw of the channel's navigation, which every
   * read makes, and with every message the live stream brings into the store (`receiveLiveMessage`).
   *
   * `#185 reply-new-thread`. A reply that arrives, from a read or the live stream, in the thread the box
   * offers to start takes the offer away, as it turns the message's grey Thread into Thread(1): "Start a
   * new thread" would be false. A reply the reader had ticked it for still goes into that thread, now as
   * a reply in it, and the note says so (`replyRoute`'s `into`); an unticked one goes to the main channel,
   * as it was going to. The words, and where they go, stay with the draft.
   */
  function followReplyStore(): void {
    if (!replyState.docked || !replyState.target) return;
    // The store this would ask is the selected channel's, so a reply whose channel
    // isn't the one on screen keeps the route it was opened with (`#3470`).
    if (replyState.channelId && String(replyState.channelId) !== String(deps.selectedChannelId())) return;
    let moved = false;
    // Asked in the column Reply was opened from, as `openReply` asked it, and with
    // the route opening decided (`#3470 vibe-talk-system-messages`). Every read
    // redraws the navigation inside its own column, so the unknown half asking the
    // active selection settled a docked reply in Main onto whichever thread the
    // right column was reading, dropping `placement:"unknown"` and naming that
    // thread as the mark's guard. The column alone wouldn't quite hold it either,
    // since a column's selection is whatever it shows now; `viewThread` is what
    // the reader acted in.
    const askAgain = (bound = false): ReplyRouting => deps.inColumn(replyState.column,
      () => replyRoute(replyState.target as ReplyMessageLike, bound, replyState.routing));
    // `#315 removed-reply-target`. Removed upstream since Reply was opened, wherever it was going: Send
    // refuses it now, and the note says so.
    if (!replyState.routing.removed && deps.removedUpstream(replyState.target.id)) {
      replyState.routing = askAgain();
      deps.el("reply-branch").checked = false;
      deps.el("reply-branch-row").hidden = true;
      moved = true;
    } else if (replyState.routing.unknown) {
      const settled = askAgain();
      if (!settled.unknown || settled.removed !== replyState.routing.removed) {
        replyState.routing = settled;
        deps.el("reply-branch").checked = false;
        deps.el("reply-branch-row").hidden = !settled.branch;
      }
    } else if (replyState.routing.branch || replyState.routing.into) {
      const bound = replyBoundForThread();
      const settled = askAgain(bound);
      if (settled.branch !== replyState.routing.branch || settled.into !== replyState.routing.into) {
        replyState.routing = settled;
        deps.el("reply-branch").checked = Boolean(settled.branch) && bound;
        deps.el("reply-branch-row").hidden = !settled.branch;
        moved = true;
      }
    }
    // `#1052 post-to-main`: the offer follows the settled route, as the branch offer does; a
    // route that no longer joins a thread takes the tick away with the offer.
    deps.el("reply-to-main-row").hidden = !(replyState.routing.thread || replyState.routing.into);
    if (deps.el("reply-to-main-row").hidden) deps.el("reply-to-main").checked = false;
    renderReplyDestination();
    if (moved) rememberDraft();
  }

  return {
    replyState, replyRoute, replyBoundForThread, rememberDraft, draftMarker, renderDraftMarkers,
    noteDraft, inSight, renderDraftChip, openSentenceReply, sentenceRowShown, pressDraftChip, draftsOffScreen, openDraft, cancelQuickReply, placeRowsInPlaceAgain,
    answerQuickReplyDiscard, quickReplyToStream, floatDockedReply, openReply, renderReplyDestination, closeReply,
    cancelReply, answerReplyDiscard, sendReply, replyPane, replyKeysHere, placeInlineReply,
    fitInlineRoom, reopenPendingReply, holdingPendingReply, noteReplyFocusLeaving, putDockedReplyAway, replyingTo,
    markReplying, followReplyStore, anchorUnder, replySight: deps.replySight,
  };
}
