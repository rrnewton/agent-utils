// The thread selector and older threads (`#624 voice-page-modularity`, moved from the legacy
// script into view/channel): what threads the store knows and what they are called, the view
// picker and heading, opening and closing a thread, the walk back through older threads, the
// thread cards, and a row's thread decoration. Why each behaves as it does is told where the
// legacy script held them. Changing the view and the selection stay the page's, injected; the
// unanswered-thread group stays with the page until the reply-counts move.

import type { Message } from "../../contract/index.ts";
import { namedRecord, systemKind, threadOf } from "../../core/channels/index.ts";
import { bindingKey, filedThreadSlug, firstLineOf, snippetLineOf, threadChoice, threadFacts, withoutSpeakerTag } from "../../present/rows/index.ts";
import type { ThreadChoice } from "../../present/rows/index.ts";
import { nodeWithin, replyRowOf } from "../../view/dom/index.ts";
import { dressSystemMark, noteRowBuilt, systemChip } from "./rows.ts";
import { OLDER_EMPTY_RECHECK_MS, OLDER_RECHECK_ATTACHED_MS, OLDER_RECHECK_UNATTACHED_MS, emptyOlderRetry } from "./readcore.ts";
import type { ClockPort } from "../../ports/index.ts";


/** How long a background read of one channel's thread list is reused by the selector. */
export const THREAD_DIRECTORY_REFRESH_MS = 60000;
/** How many threads one picker page lists, newest activity first (`#2919
 * thread-picker-pinned-paging`: the shortlist is a page now, not a cap). */
export const THREAD_SELECT_LIMIT = 8;

/** One answer of the pinned-threads route (`#2919 thread-picker-pinned-paging`). */
export interface PinnedThreadsPayload {
  threads: Array<{ id: unknown; hue?: unknown }>;
  has_more: boolean;
  next_before: string | null;
  total: number;
  revision: number;
  notice?: string;
}
/** Longest name the selector shows, in characters. */
export const THREAD_TITLE_CHARS = 28;

/** What the thread list asks of the page. */
export interface ThreadListDependencies {
  byId(id: string): HTMLElement;
  leftById(id: string): HTMLElement;
  inThisColumn<A extends unknown[]>(fn: (...args: A) => void): (...args: A) => void;
  inColumn<T>(column: unknown, fn: () => T): T;
  side(): boolean;
  threading(): boolean;
  currentCanon(): { channel: string; scope: string; threads: Array<{ id: unknown }>; messages: Message[]; views: Map<string, { more: boolean; cursor: string | null; floor: number | null; live?: boolean; newest?: string | null; fullAt?: number }> };
  selectedChannelId(): string;
  selection(): { view: string; threadId: unknown; thread: unknown; origin: string };
  pendingThreadTimes(): Map<string, number>;
  messageText(message: Message): string;
  timeOf(message: Message): number;
  sideColumnUp(): boolean;
  renderSideColumn(): void;
  threadListOffered(): boolean;
  layoutFit(): boolean;
  layoutColumns(): boolean;
  layoutThreadList(): boolean;
  changeChannelView(view: string, id?: string, summary?: unknown, origin?: string | null, before?: unknown, drill?: { id: string; top: number } | null): unknown;
  defaultChannelView(): string;
  chooseView(view: string): void;
  /** `#1608`: open the Transcripts view (the picker's Transcripts entry). */
  openTranscripts?(): void;
  /** `#1608`: whether the Transcripts view is the one on screen. */
  transcriptsOpen?(): boolean;
  /** `#1608`: leave the Transcripts view for another picker choice. A thread
   * or two columns keeps a waiting reply waiting through the close, and the
   * destination asks once it has drawn (`#3359` review). */
  closeTranscripts?(reply?: "ask" | "keep" | "down"): void;
  /** Hold a waiting reply through a thread's or columns' transition
   * (`holdingPendingReply`): the picker's scope covers Transcripts'
   * close, and the destination's own hold nests inside it. Optional
   * for doubles. */
  holdingPendingReply?<T>(act: () => T): T;
  /** `#2251`: the search field names the view it searches; redrawn with the picker. Optional for doubles. */
  renderSearchScope?(): void;
  openThreadFromList(id: string, summary: unknown): unknown;
  selectSideThread(id: string, summary: unknown): unknown;
  closeSideThread(): unknown;
  setLayout(name: string, on: boolean): unknown;
  paintCard(row: HTMLElement, choice: ThreadChoice, tally: unknown): void;
  fetchTimeline(path: string): Promise<unknown>;
  foldTimelineDelta(payload: unknown, sent: string, view: string, thread: unknown): boolean;
  foldTimelinePage(payload: unknown, older: boolean, view: string, thread: unknown): void;
  isCursorRefusal(error: unknown): boolean;
  refreshFailed(payload: unknown): boolean;
  saveChannelScope(): void;
  syncUnreadReplies(): void;
  /** `#1985`: repaint the channel rows' thread chips in the pass summaries land in. Optional. */
  renderChannelRows?(): void;
  renderSideFreshness(): void;
  sideCardReplies(choice: ThreadChoice, tally: unknown): string;
  sideCardUnread(choice: ThreadChoice, tally: unknown): string;
  sideCardRepliesText?: never;
  threadIsRead(choice: ThreadChoice, unread: string): boolean;
  cardOpener(prefix: string, replies: string, unread: string, open: () => void, binding?: import("../../present/rows/index.ts").CardBinding | null): HTMLElement;
  bindingMarker(prefix: string, binding: import("../../present/rows/index.ts").CardBinding): HTMLSpanElement;
  toggleLitCard(id: string, row: HTMLElement): void;
  paintLitCard(row: HTMLElement, id: string): void;
  enterCard(id: string, summary: unknown, row: HTMLElement): unknown;
  cardMessageCount(choice: ThreadChoice, tally: unknown): { messages: number; exact: boolean };
  searchable(row: Element, ...parts: unknown[]): void;
  threadHue(id: unknown): string;
  threadReplyCount(id: string, message: Message): number;
  threadCount(count: number | null, exact: boolean): string;
  repliesOf(message: Message): { count: number; exact: boolean };
  paintThreadBadge(badge: HTMLElement, id: string, replies: number, unanswered: boolean, slug?: string): void;
  unansweredRoot(message: Message, reported: number, held: number, exact: unknown): boolean;
  startThread(id: string): unknown;
  openReply(messages: Message[], row: HTMLElement): unknown;
  sayRowShortcut(el: Element, name: string): void;
  guardQuietly<T>(fn: () => T): (...args: unknown[]) => Promise<unknown>;
  toggleGathered(id: string, row: HTMLElement): unknown;
  rootOverflowsCard(root: Message | null | undefined): boolean;
  threadsViewKey(): string;
  setTextIfChanged(el: HTMLElement, text: string): void;
  mainColumn(): unknown;
  replyTally(): unknown;
  pageLimit: number;
  currentComplete(): boolean;
  reconcileMs(): number;
  withPendingThreads(summaries: readonly unknown[]): unknown[];
  cardView(choice: ThreadChoice): { mode: string; text: string };
  openReplyFromRow(row: HTMLElement): unknown;
  threadReplies(id: string, message: Message): { count: number | null; exact: boolean };
  /** The channel's explicit thread-pin records (`#1550 thread-list-pins`), as the server lists them. Optional: without it the list reads and writes through the server API itself, with the page's kept token. */
  readThreadPins?(channel: string): Promise<{ records: Array<{ thread_id: string; pinned: boolean }> }>;
  /** Set one thread's pin on the server (`#1550 thread-list-pins`). Optional, as above. */
  setThreadPin?(channel: string, threadId: string, pinned: boolean): Promise<unknown>;
  /** One page of the channel's pinned threads from the server's copy (`#2919
   * thread-picker-pinned-paging`). Optional: without it the Pinned filter is not offered. */
  readPinnedThreads?(channel: string, before: string | null, limit: number): Promise<PinnedThreadsPayload>;
  /** `#2848`: draw a landed thread list on the one-column list, when it is on screen. Optional for doubles. */
  drawThreadsPage?(payload: unknown): void;
  /** `#3207`: the pending step's recheck timers, and whether the stream can hear its event. */
  clock: ClockPort;
  streamAttached(): boolean;
  /** `#3469`: the credential one act belongs to. Optional for doubles. */
  captureCredential?(): () => boolean;
}

/** The thread list's commands and questions. */
export interface ThreadList {
  noteThreadListLanded(channel: string): void;
  threadWords(choice: ThreadChoice): { named: string; said: string };
  threadName(choice: ThreadChoice | null, chars?: number): string;
  threadChoices(): ThreadChoice[];
  openThreadChoice(): ThreadChoice | null;
  knownThreadChoice(id: string, summary: unknown): ThreadChoice;
  openThreadName(): string;
  olderThreadsOnServer(): boolean;
  renderThreadSelect(): void;
  /** Redraw the thread picker's pop-up while it is open, and nothing while it is shut (`#1906`). */
  refreshOpenPicker(): void;
  renderThreadHeading(): unknown;
  onThreadSelect(): unknown;
  refreshThreadDirectory(): Promise<boolean>;
  openThread(id: unknown, summary?: unknown, drill?: { id: string; top: number } | null): unknown;
  closeThread(): unknown;
  olderThreadsToRead(): boolean;
  loadOlderThreads(): Promise<void>;
  /** `#2848`: fold a landed thread list from its live event, with no further request. */
  takeThreadsEvent(event: unknown): void;
  /** `#3207`: the stream's `older` event, where it ends this list's pending step. */
  takeOlderEvent(event: { channel_id?: unknown; view?: unknown; thread_id?: unknown; before?: unknown; ok?: unknown }): void;
  olderThreadsFailure(): string;
  /** `#2848`: the being-read notice the last list answer carried, or "". */
  threadListNotice(): string;
  threadCards(summaries: readonly unknown[]): HTMLElement[];
  addThreadDecoration(meta: HTMLElement, message: Message, row: HTMLElement, everyThread?: boolean): void;
  gatherCount(id: string, message: Message, held?: number): { count: number | null; exact: boolean };
  threadPagesLoading(): boolean;
  noteNewestThreadPage(channel: string, payload: { has_more?: boolean; next_before?: string }): void;
  threadListFailure(channel: string): string;
  readonly directoryReadAt: Map<string, number>;
  threadListLandedAt(channel: string): number | undefined;
  forgetDirectoryRead(channel: string): void;
  /**
   * Forget everything the list was read into (`#3469`): each channel's throttle, the walk's
   * cursor and every channel's picker pages. Only the reader's Pinned choice survives, since
   * that's theirs and not the server's answer, and a Pinned filter standing open is read
   * again from its first page rather than left saying there are none. The thread-pin records
   * stay too — that route excludes system traffic always, so they didn't change. A
   * `credential` forget is the same owner without those two mercies (`#3469` review):
   * the records were read with that token, the picker states name its channels, and
   * nothing is read again until a credential has been proved.
   */
  forgetReadState(how?: "toggle" | "credential"): void;
}

/** No thread list read, no walk back under way. */
export function createThreadList(deps: ThreadListDependencies): ThreadList {
  const el = deps.byId;
  /** The reply session's counted hold, where the page wired one. */
  const holdingPendingReply = <T>(act: () => T): T =>
    deps.holdingPendingReply ? deps.holdingPendingReply(act) : act();
  const leftEl = deps.leftById;

  const threadDirectoryReadAt = new Map<string, number>();
  const threadDirectoryInFlight = (() => {
    let current = "";
    return {
      isFor: (channel: string): boolean => current === channel,
      begin: (channel: string): void => { current = channel; },
      end: (channel: string): void => { if (current === channel) current = ""; },
      clear: (): void => { current = ""; },
    };
  })();
  const threadListFailures = new Map<string, string>();
  // `#2848`: the notice a being-read list answer carried, per channel, until a landed
  // answer or its event clears it. Rendered from here, not only by the fold that
  // brought it, so a redraw from held rows cannot clear it.
  const listNotices = new Map<string, string>();
  const threadListLandedAt = new Map<string, number>();
  /**
   * The thread index built this turn, and the canon it was built from (`#2066
   * vibe-talk-page-freeze`): one picker render asks for the index several times
   * (choices, the open thread, each known thread), and each asking used to rescan
   * the whole canon. Within one task the canon cannot change, so the same index
   * answers them all; it is forgotten as the turn ends, never across one.
   */
  let indexThisTurn: { canon: unknown; byId: Map<string, ThreadChoice> } | null = null;
  /** Moved by `forgetReadState`, so a directory read asked before it neither lands nor blocks
   * the read that replaces it (`#3469`). */
  let directoryGeneration = 0;
  // `#3469`: a generation (or a picker state's identity) only moves once
  // a forget runs, so neither can see another tab's swap that nothing
  // has captured yet, and neither is asked again by itself after a
  // call that doesn't look like a request -- ensuring pins, invalidating
  // pinned pages, saving the scope -- takes a capture and runs the
  // whole forget nested inside a landing. Every act here therefore
  // captures the credential where it starts and re-asks that capture
  // after each such call, before it folds, saves, arms or draws.
  // Asking is itself what notices an unnoticed swap.
  const capture = (): (() => boolean) => deps.captureCredential?.() ?? (() => true);

  function noteThreadListLanded(channel: string): void {
    threadListFailures.delete(channel);
    threadListLandedAt.set(channel, Date.now());
  }

  function threadWords(choice: ThreadChoice): { named: string; said: string } {
    let named = "";
    const fromRoot = choice && choice.named && rootNamesShown(choice) ? choice.named : null;
    for (const source of [choice && choice.summary, fromRoot] as Array<{ display_name?: unknown; summary?: unknown } | null>) {
      const name = source && typeof source.display_name === "string" ? source.display_name.trim() : "";
      const said = source && typeof source.summary === "string" ? source.summary.trim() : "";
      if (name && said) return { named: name, said };
      if (!named) named = name;
    }
    return { named, said: "" };
  }

  function rootNamesShown(choice: ThreadChoice): boolean {
    const record = choice.named as { reply_count_exact?: boolean; reply_count?: number } | null;
    if (record && record.reply_count_exact === false) return true;
    const replies = Math.max(typeof choice.count === "number" ? choice.count : 0,
      record && typeof record.reply_count === "number" ? record.reply_count : 0);
    return replies + 1 >= (deps.rootOverflowsCard(choice.root) ? 2 : 3);
  }

  /** The slug a picker row leads with: `@agent` for a bang-bound thread, else its filed name. */
  function threadSlug(choice: ThreadChoice | null): string {
    if (!choice) return "";
    const agent = bangAgent(choice);
    if (agent) return `@${agent}`;
    return threadWords(choice).named;
  }

  /** The readable title beside the slug: the server's title, else the root's title line
   * (skipping a leading quote block, `#1814`; 80 at most). */
  function threadTitle(choice: ThreadChoice | null): string {
    if (!choice) return "";
    const summary = choice.summary as { title?: unknown } | null;
    const titled = summary && typeof summary.title === "string" && summary.title.trim() !== "Thread"
      ? summary.title : "";
    const slug = threadSlug(choice);
    if (titled) {
      const title = withoutSpeakerTag(firstLineOf(titled, Infinity));
      if (title && title !== slug) return title;
    }
    // `#3222`: a card's title starts with the subject, not "[opus 5]".
    const title = snippetLineOf(choice.root ? deps.messageText(choice.root) : "");
    return title && title !== slug ? title : "";
  }

  function threadName(choice: ThreadChoice | null, chars: number = THREAD_TITLE_CHARS): string {
    if (!choice) return "Thread";
    const slug = threadSlug(choice);
    const title = threadTitle(choice);
    // Full form (`Infinity`, the picker pop-up and headings): slug plus title, the
    // title alone while unnamed — never a 28-character prefix (`#1563`).
    if (!Number.isFinite(chars) || chars >= 80) {
      if (slug && title) return `${slug} · ${title}`;
      return slug || title || "Thread";
    }
    for (const source of [slug, title]) {
      const name = firstLineOf(source, chars);
      if (name) return name;
    }
    return "Thread";
  }

  function threadLabel(choice: ThreadChoice, chars: number = THREAD_TITLE_CHARS): string {
    const name = threadName(choice, chars);
    // `#2812`: at most the agent's name joins the visible label — the state sentence is
    // for title/aria only, never the select's or picker's text.
    const bound = choice.binding ? `@${choice.binding.agent}` : "";
    // `#3469`: the native select can't hold a chip, so the word itself joins
    // the label — which is also what the pop-up row's aria says, beside its chip.
    const system = systemKind(choice) === null ? "" : "System";
    return [threadFacts(choice as never) as string, system, bound, name].filter((part) => part !== "").join(" · ");
  }

  // Thread pins (`#1550 thread-list-pins`). The server's store is the truth:
  // explicit records come from `GET .../thread-pins`; a bang-bound thread
  // (root `!@NAME`, recorded by the bridge in `thread-bindings.json`, #917)
  // is pinned by default, and a record with `pinned: false` is its unpin,
  // which sticks. Never localStorage as the source of truth, never Slack.
  let pinRecords = new Map<string, boolean>();
  let pinChannel = "";
  let pinLoadInFlight = "";
  // `#1986 vibe-talk-one-page-complete-rows`: the thread-pin revision and channel summary the
  // last timeline answer carried, so a change another device made re-reads the pin records
  // here, on a read that already happened, as message pins do by their revision.
  let threadPinsRevisionSeen: number | null = null;
  let channelSummarySeen: { unread_reply_count?: unknown } | null = null;

  /** The agent thread `choice` is bang-bound to, from its root's `!@NAME`. */
  function bangAgent(choice: ThreadChoice | null): string | null {
    const content = choice && choice.root ? String((choice.root as { content?: unknown }).content || "") : "";
    const first = content.split(/\s+/).find((word) => word !== "") || "";
    const name = first.startsWith("!@") ? first.slice(2) : "";
    const valid = name !== "" && name.length <= 32 && /^[a-z]$/.test(name[0] as string)
      && [...name].every((ch) => /[a-z0-9-]/.test(ch));
    return valid ? name : null;
  }

  /** Whether `choice` is pinned: its explicit record, else its bang default. */
  function threadIsPinned(choice: ThreadChoice): boolean {
    const explicit = pinRecords.get(choice.id);
    if (explicit !== undefined) return explicit;
    // `#1986 vibe-talk-one-page-complete-rows`: the server's resolved pin, when a record
    // carries one, before the local bang derivation it replaces. Slice 2: the root's own
    // record on the messages page, then the thread list's summary.
    if (typeof choice.root?.thread?.pinned === "boolean") return choice.root.thread.pinned;
    if (typeof choice.summary?.pinned === "boolean") return choice.summary.pinned;
    return bangAgent(choice) !== null;
  }

  async function readThreadPins(channel: string): Promise<{ records: Array<{ thread_id: string; pinned: boolean }> }> {
    if (!deps.readThreadPins) return { records: [] };
    return deps.readThreadPins(channel);
  }

  async function writeThreadPin(channel: string, threadId: string, pinned: boolean): Promise<void> {
    if (!deps.setThreadPin) return;
    await deps.setThreadPin(channel, threadId, pinned);
  }

  /** Read the channel's pin records once per channel; a landed read re-draws. */
  function ensureThreadPins(): void {
    const channel = String(deps.selectedChannelId());
    if (!channel || pinChannel === channel || pinLoadInFlight === channel) return;
    const stands = capture();
    if (!stands()) return;
    pinLoadInFlight = channel;
    // The directory generation covers the records too (`#3469` review): a load a
    // forget overtook neither lands its records nor clears its replacement's mark.
    const generation = directoryGeneration;
    void readThreadPins(channel).then((payload) => {
      if (generation !== directoryGeneration || !stands()) return;
      pinRecords = new Map((payload.records || []).map((r) => [String(r.thread_id), Boolean(r.pinned)]));
      pinChannel = channel;
      // `#2919`: the records moved (or first landed): fetched pinned pages are stale.
      // Invalidating can start the open filter's refetch, whose capture
      // can forget nested here (`#3469`), so the draw asks again.
      invalidatePinnedPages();
      if (generation === directoryGeneration && stands()) renderThreadSelect();
    }).catch(() => {
      // No list: defaults alone (bang-bound pinned) still order the picker.
    }).finally(() => {
      if (generation === directoryGeneration && pinLoadInFlight === channel) pinLoadInFlight = "";
    });
  }

  /** Pin or unpin `choice` on the server, then re-draw. */
  function toggleThreadPin(choice: ThreadChoice): void {
    const stands = capture();
    if (!stands()) return;
    const channel = String(deps.selectedChannelId());
    const next = !threadIsPinned(choice);
    pinRecords.set(choice.id, next);
    renderThreadSelect();
    // The directory generation covers the write as it covers the load
    // above (`#3469`): a write a forget overtook mustn't invalidate the
    // standing picker, and its catch mustn't delete a record from
    // whichever map stands by then — over a recovery, that record is
    // the replacement's own.
    const generation = directoryGeneration;
    void writeThreadPin(channel, choice.id, next).then(() => {
      if (generation !== directoryGeneration || !stands()) return;
      // `#2919`: the server's pinned set moved; the filtered pages refetch.
      invalidatePinnedPages();
    }).catch(() => {
      if (generation !== directoryGeneration || !stands()) return;
      pinRecords.delete(choice.id);
      invalidatePinnedPages();
      if (generation === directoryGeneration && stands()) renderThreadSelect();
    });
  }

  /** Choices with pinned threads first; each group newest activity first. */
  function orderedThreadChoices(): ThreadChoice[] {
    const choices = threadChoices();
    return [
      ...choices.filter((choice) => threadIsPinned(choice)),
      ...choices.filter((choice) => !threadIsPinned(choice)),
    ];
  }

  // Picker paging and the Pinned filter (`#2919 thread-picker-pinned-paging`).
  // The shortlist is pages of the history in the stable order `threadChoices`
  // keeps (activity, then id, both descending). Each mode keeps its own page;
  // the place — filter and page — survives close and reopen, per channel, for
  // the life of the page. Pinned pages come from the server's cache-only
  // pinned-threads route and are held here, never folded into the store.
  interface PinnedPageData { choices: ThreadChoice[]; nextBefore: string | null }
  interface PickerState {
    pinnedOnly: boolean;
    pageAll: number;
    pagePinned: number;
    pinnedPages: Map<number, PinnedPageData>;
    pinnedById: Map<string, unknown>;
    pinnedTotal: number | null;
    loading: string;
    failure: string;
  }
  const pickerStates = new Map<string, PickerState>();
  // Where the next draw lands the pane after a page turn: Back (older) at its
  // bottom, Forward (newer) at its top — the rows either side of the boundary
  // are neighbours, so the reader continues across it.
  let pickerScrollIntent: "bottom" | "top" | null = null;

  function pickerState(): PickerState {
    const channel = String(deps.selectedChannelId());
    let state = pickerStates.get(channel);
    if (!state) {
      state = { pinnedOnly: false, pageAll: 1, pagePinned: 1,
        pinnedPages: new Map(), pinnedById: new Map(), pinnedTotal: null,
        loading: "", failure: "" };
      pickerStates.set(channel, state);
    }
    return state;
  }

  /**
   * Whether `state` is still the picker the reader stands in (`#3469`).
   * The channel can't say: both forgets can leave the reader on the
   * same channel, the credential's by clearing the map and the toggle's by
   * putting a fresh object in the old one's place, so identity is the
   * whole of the question and no generation is needed beside it.
   * Looked up rather than asked of `pickerState`, which would make a
   * state for a channel a forget had just emptied — or for `""`.
   */
  function pickerStands(state: PickerState): boolean {
    return pickerStates.get(String(deps.selectedChannelId())) === state;
  }

  function pickerFiltered(state: PickerState): boolean {
    return state.pinnedOnly && typeof deps.readPinnedThreads === "function";
  }

  /** The held choices of the unfiltered page the state stands on, newest first. */
  function unfilteredPageChoices(state: PickerState): ThreadChoice[] {
    const held = threadChoices();
    const lastHeld = Math.max(1, Math.ceil(held.length / THREAD_SELECT_LIMIT));
    if (state.pageAll > lastHeld && !olderThreadsToRead()) state.pageAll = lastHeld;
    if (state.pageAll < 1) state.pageAll = 1;
    return held.slice((state.pageAll - 1) * THREAD_SELECT_LIMIT, state.pageAll * THREAD_SELECT_LIMIT);
  }

  /** How many unfiltered pages there are, once the walk has ended; else null. */
  function unfilteredPageCount(): number | null {
    const channel = String(deps.selectedChannelId());
    if (!threadListLandedAt.has(channel) || olderThreadsToRead()) return null;
    return Math.max(1, Math.ceil(threadChoices().length / THREAD_SELECT_LIMIT));
  }

  interface PickerPageView {
    choices: ThreadChoice[];
    label: string;
    canBack: boolean;
    canForward: boolean;
    showPager: boolean;
    loading: string;
    failure: string;
    emptyText: string;
  }

  function pickerPageView(state: PickerState): PickerPageView {
    if (pickerFiltered(state)) {
      const page = state.pinnedPages.get(state.pagePinned);
      const choices = page ? page.choices : [];
      const pages = state.pinnedTotal === null ? null
        : Math.max(1, Math.ceil(state.pinnedTotal / THREAD_SELECT_LIMIT));
      return {
        choices,
        label: pages === null ? `Page ${state.pagePinned}` : `Page ${state.pagePinned} of ${pages}`,
        canBack: Boolean(page && page.nextBefore) || state.pinnedPages.has(state.pagePinned + 1),
        canForward: state.pagePinned > 1,
        showPager: (pages !== null && pages > 1) || state.pagePinned > 1,
        loading: state.loading,
        failure: state.failure,
        emptyText: !state.loading && !state.failure && choices.length === 0 ? "No pinned threads" : "",
      };
    }
    const choices = unfilteredPageChoices(state);
    const held = threadChoices().length;
    const pages = unfilteredPageCount();
    const canBack = state.pageAll * THREAD_SELECT_LIMIT < held || olderThreadsToRead();
    return {
      choices,
      label: pages === null ? `Page ${state.pageAll}` : `Page ${state.pageAll} of ${pages}`,
      canBack,
      canForward: state.pageAll > 1,
      showPager: canBack || state.pageAll > 1 || (pages !== null && pages > 1),
      loading: state.loading,
      failure: state.failure,
      emptyText: "",
    };
  }

  /** Fetch pinned pages up to `target`, walking the route's keyset cursors. */
  async function loadPinnedPage(state: PickerState, target: number, refresh = false): Promise<void> {
    if (!deps.readPinnedThreads || !pickerStands(state)) return;
    const stands = capture();
    if (!stands()) return;
    const channel = String(deps.selectedChannelId());
    state.loading = "pinned";
    state.failure = "";
    renderThreadSelect();
    try {
      for (let page = 1; page <= target; page++) {
        if (!refresh && state.pinnedPages.has(page)) continue;
        const before = page === 1 ? null : state.pinnedPages.get(page - 1)?.nextBefore ?? null;
        if (page > 1 && !before) break;
        const payload = await deps.readPinnedThreads(channel, before, THREAD_SELECT_LIMIT);
        // `#3469`: a forget inside the wait leaves the channel standing
        // and this state held by nobody, so the channel test that stood
        // here let the loop walk its remaining pages under the
        // replacement. Identity covers the channel too — this state is
        // filed under it alone.
        if (!pickerStands(state) || !stands()) return;
        if (refresh) {
          for (const held of [...state.pinnedPages.keys()]) {
            if (held > page) state.pinnedPages.delete(held);
          }
        }
        const summaries = Array.isArray(payload.threads) ? payload.threads : [];
        const choices = summaries.map((summary) => {
          const id = String((summary as { id: unknown }).id);
          state.pinnedById.set(id, summary);
          return threadChoice(id, summary as never);
        }).sort((a, b) =>
          (Number.isFinite(b.at) ? b.at : 0) - (Number.isFinite(a.at) ? a.at : 0)
          || (a.id < b.id ? 1 : a.id > b.id ? -1 : 0));
        state.pinnedPages.set(page, {
          choices,
          nextBefore: typeof payload.next_before === "string" ? payload.next_before : null,
        });
        state.pinnedTotal = typeof payload.total === "number" ? payload.total : choices.length;
      }
      while (state.pagePinned > 1 && !(state.pinnedPages.get(state.pagePinned)?.choices.length)) {
        state.pagePinned -= 1;
      }
    } catch (error) {
      // A failure for a picker a forget replaced isn't the standing
      // picker's to wear (`#3469`), and neither is its redraw below.
      if (pickerStands(state) && stands()) {
        const detail = ((error as { detail?: string; message?: string })?.detail
          || (error as { message?: string })?.message) || "the server did not answer";
        state.failure = `Could not load pinned threads: ${detail.replace(/[.\s]+$/, "")}.`;
      }
    } finally {
      // The loading mark goes either way, since it's this state's alone
      // and clearing it can't unlock a replacement. Leaving it standing
      // would strand a channel the reader merely left mid-load, whose
      // state the map still holds, saying it loads for good.
      state.loading = "";
      if (pickerStands(state) && stands()) renderThreadSelect();
    }
  }

  /**
   * Read `state`'s pinned page again while the filter stands open, which is the one
   * surface a forgotten page strands: a closed filter refetches when it reopens, and
   * the unfiltered choices come from the store. `loadPinnedPage` marks the loading
   * before its first wait, so the pane never flashes "No pinned threads" on the way.
   */
  function refetchOpenPinnedFilter(state: PickerState): void {
    if (pickerFiltered(state) && pickerPopup && !pickerPopup.hidden) {
      void loadPinnedPage(state, state.pagePinned);
    }
  }

  /** Forget the fetched pinned pages; refetch the kept page while the filter stands open. */
  function invalidatePinnedPages(): void {
    const state = pickerState();
    state.pinnedPages.clear();
    refetchOpenPinnedFilter(state);
  }

  /** Back: further back in the history — fill a short page first, then turn. */
  async function pickerBack(): Promise<void> {
    const stands = capture();
    if (!stands()) return;
    const state = pickerState();
    if (state.loading) return;
    state.failure = "";
    if (pickerFiltered(state)) {
      const next = state.pagePinned + 1;
      if (!state.pinnedPages.has(next)) await loadPinnedPage(state, next);
      // `#3469`: the load standing down isn't the act standing down. A
      // page another load of this state held before the forget would
      // still turn a picker nobody holds, and leave its scroll intent
      // standing for the replacement's next draw.
      if (!pickerStands(state) || !stands()) return;
      if (state.pinnedPages.get(next)?.choices.length) {
        state.pagePinned = next;
        pickerScrollIntent = "bottom";
        renderThreadSelect();
      }
      return;
    }
    let view = pickerPageView(state);
    if (!view.canBack) return;
    const wasShort = view.choices.length < THREAD_SELECT_LIMIT;
    if (!wasShort && state.pageAll * THREAD_SELECT_LIMIT < threadChoices().length) {
      state.pageAll += 1;
      pickerScrollIntent = "bottom";
      renderThreadSelect();
      return;
    }
    // The standing page is short, or full at the held end: read older pages
    // until it fills (a short page fills where it stands) or the next page
    // exists to turn to (a full page turns), or the walk ends.
    state.loading = "older";
    renderThreadSelect();
    for (;;) {
      const heldBefore = threadChoices().length;
      await loadOlderThreads();
      // `#3469`: the walk a forget overtook lands nothing of its own, so
      // this loop then read the replacement's store as though the walk
      // had filled it — went on reading older pages for the old page
      // where the recovery left it short, or turned it and left the
      // scroll intent behind where the recovery filled it. The pending
      // and failure tests below are the standing walk's, not this one's.
      // The mark goes as `loadPinnedPage`'s does, for a channel left
      // mid-load rather than forgotten.
      if (!pickerStands(state) || !stands()) {
        state.loading = "";
        return;
      }
      // `#3207`: pending stops without turning or claiming failure; the retake's
      // render fills a short page in place (a full page will not auto-turn).
      if (olderThreadsPending()) {
        state.loading = "";
        renderThreadSelect();
        return;
      }
      if (olderThreadsFailure()) {
        state.loading = "";
        state.failure = olderThreadsFailure();
        renderThreadSelect();
        return;
      }
      view = pickerPageView(state);
      const done = wasShort
        ? view.choices.length >= THREAD_SELECT_LIMIT
        : state.pageAll * THREAD_SELECT_LIMIT < threadChoices().length;
      if (done || !olderThreadsToRead() || threadChoices().length === heldBefore) break;
    }
    state.loading = "";
    if (!wasShort && state.pageAll * THREAD_SELECT_LIMIT < threadChoices().length) {
      state.pageAll += 1;
    }
    pickerScrollIntent = "bottom";
    renderThreadSelect();
  }

  /** Forward: toward the newest page. Never reads — every page walked is held. */
  function pickerForward(): void {
    const state = pickerState();
    if (state.loading) return;
    state.failure = "";
    if (pickerFiltered(state)) {
      if (state.pagePinned <= 1) return;
      state.pagePinned -= 1;
    } else {
      if (state.pageAll <= 1) return;
      state.pageAll -= 1;
    }
    pickerScrollIntent = "top";
    renderThreadSelect();
  }

  function togglePinnedFilter(): void {
    const state = pickerState();
    state.pinnedOnly = !state.pinnedOnly;
    state.failure = "";
    pickerScrollIntent = "bottom";
    renderThreadSelect();
    if (pickerFiltered(state)) void loadPinnedPage(state, state.pagePinned);
  }

  function threadIndex(): Map<string, ThreadChoice> {
    const canon = deps.currentCanon();
    if (indexThisTurn && indexThisTurn.canon === canon) return indexThisTurn.byId;
    const byId = new Map<string, ThreadChoice>();
    if (!deps.threading() || canon.channel !== String(deps.selectedChannelId())) return byId;
    const pending = deps.pendingThreadTimes();
    const answered = new Set(canon.messages.filter((held: Message) => {
      const thread = (held as { thread?: { is_root?: boolean; id?: unknown } }).thread;
      return threadOf(held as never) && thread && thread.is_root !== true;
    }).map((held: Message) => String(((held as { thread?: { id?: unknown } }).thread as { id?: unknown }).id)));
    for (const summary of canon.threads) {
      const id = String((summary as { id: unknown }).id);
      if (id !== canon.scope) byId.set(id, threadChoice(id, summary as never));
    }
    for (const message of canon.messages) {
      const id = threadOf(message as never);
      if (!id || id === canon.scope) continue;
      const at = deps.timeOf(message);
      const thread = (message as { thread?: { is_root?: boolean; reply_count?: number } }).thread;
      const root = thread && thread.is_root ? message : null;
      const known = byId.get(id);
      if (!known) {
        if (root && (thread?.reply_count !== 0 || pending.has(id) || answered.has(id))) {
          byId.set(id, threadChoice(id, null, root));
        }
        continue;
      }
      if (Number.isFinite(at)) known.at = Number.isFinite(known.at) ? Math.max(known.at, at) : at;
      if (root) known.root = root;
      if (namedRecord(root as never)) known.named = (root as Message).thread as never;
      if (root && !Number.isFinite(known.started)) known.started = at;
    }
    for (const [id, at] of pending) {
      const known = byId.get(id);
      if (known) known.at = Number.isFinite(known.at) ? Math.max(known.at, at) : at;
    }
    if (typeof queueMicrotask === "function") {
      indexThisTurn = { canon, byId };
      queueMicrotask(() => {
        if (indexThisTurn && indexThisTurn.byId === byId) indexThisTurn = null;
      });
    }
    return byId;
  }

  function threadChoices(): ThreadChoice[] {
    const when = (choice: ThreadChoice): number => (Number.isFinite(choice.at) ? choice.at : 0);
    // `#2919 thread-picker-pinned-paging`: the id tie-break makes the order total —
    // the server copy's own order — so two draws of one store always agree on pages.
    return [...threadIndex().values()].sort((a, b) =>
      when(b) - when(a) || (a.id < b.id ? 1 : a.id > b.id ? -1 : 0));
  }

  function openThreadChoice(): ThreadChoice | null {
    if (deps.selection().view !== "thread" || !deps.selection().threadId) return null;
    return knownThreadChoice(String(deps.selection().threadId), deps.selection().thread);
  }

  function knownThreadChoice(id: string, summary: unknown): ThreadChoice {
    const listed = threadIndex().get(id);
    if (listed) return listed;
    const root = deps.currentCanon().channel === String(deps.selectedChannelId())
      ? deps.currentCanon().messages.find((message) => {
          const thread = (message as { thread?: { is_root?: boolean } }).thread;
          return threadOf(message as never) === id && thread && thread.is_root === true;
        }) : null;
    return threadChoice(id, summary as never, root || null);
  }

  function openThreadName(): string {
    const open = openThreadChoice();
    const name = open ? threadName(open) : "Thread";
    return name === "Thread" ? "this thread" : name;
  }

  function olderThreadsOnServer(): boolean {
    if (deps.currentCanon().channel !== String(deps.selectedChannelId())) return false;
    const cover = deps.currentCanon().views.get(deps.threadsViewKey());
    return Boolean(cover && cover.more);
  }

  const VIEW_CHOICES: ReadonlyArray<[string, string]> = [["main", "Main"], ["flat", "All"], ["threads", "Thread list"], ["columns", "Two columns"]];

  function viewChoiceOnScreen(): string {
    if (deps.transcriptsOpen && deps.transcriptsOpen()) return "transcripts";
    if (deps.layoutColumns()) return "columns";
    if (deps.layoutThreadList()) return "threads";
    if (deps.selection().view === "thread" && deps.selection().threadId) return `thread:${deps.selection().threadId}`;
    return deps.selection().view === "flat" ? "flat" : "main";
  }

  function renderThreadSelect(): void {
    // `#2848`: in the one-column list the being-read notice stands over the cards,
    // written from list state so a redraw from held rows cannot clear it.
    if (deps.layoutThreadList()) {
      const notice = listNotices.get(String(deps.selectedChannelId())) || "";
      const noticeEl = el("timeline-notice");
      noticeEl.textContent = notice;
      noticeEl.hidden = !notice;
    }
    const select = el("thread-select") as HTMLSelectElement;
    const options: Array<[string, string]> = [["main", "Main"]];
    if (deps.threading()) {
      options.push(["flat", "All"]);
      if (deps.threadListOffered()) {
        // The label stays plain (`#2632`, liaison 1456): the unread count lives on the cards,
        // the header and Main's chip, not on the picker's words for the list itself.
        options.push(["threads", "Thread list"]);
        if (deps.layoutFit()) options.push(["columns", "Two columns"]);
      }
      // `#1608 agent-transcripts-timeline`: Transcripts, with the views,
      // before the threads — and only where the service has threads for
      // traces to sit in.
      options.push(["transcripts", "Transcripts"]);
      // `#2919 thread-picker-pinned-paging`: the options mirror the pop-up's
      // current page, so a thread chosen from any page is a real option value.
      // Within the page the native menu keeps its pinned-first order.
      const state = pickerState();
      const shown = pickerFiltered(state)
        ? pickerPageView(state).choices
        : orderedThreadChoices().filter((choice) =>
            unfilteredPageChoices(state).some((held) => held.id === choice.id));
      for (const choice of shown) options.push([`thread:${choice.id}`, threadLabel(choice, Infinity)]);
      const open = openThreadChoice();
      if (open && !shown.some((choice) => choice.id === open.id)) {
        options.push([`thread:${open.id}`, threadLabel(open, Infinity)]);
      }
    }
    const current = viewChoiceOnScreen();
    const signature = JSON.stringify(options);
    if (select.getAttribute("data-options") !== signature) {
      select.replaceChildren(...options.map(([value, label]) => {
        const option = document.createElement("option");
        option.value = value;
        option.textContent = label;
        return option;
      }));
      select.setAttribute("data-options", signature);
    }
    select.value = current;
    select.disabled = !deps.threading();
    const why = deps.threading()
      ? "Which view of the channel to read: Main, All, the thread list, two columns, or one thread."
      : "This channel's chat service does not offer threads here, so Main is the whole channel.";
    const shownThread = current.startsWith("thread:") ? openThreadChoice() : null;
    const title = shownThread ? `${threadName(shownThread, Infinity)}\n${why}` : why;
    if (select.title !== title) select.title = title;
    (deps.setTextIfChanged as (el: HTMLElement, text: string) => void)(leftEl("thread-select-note"), deps.threading() ? "" : why);
    if (deps.sideColumnUp()) deps.renderSideColumn();
    mountThreadPickerPopup(select);
    if (pickerPopup && !pickerPopup.hidden) drawThreadPickerPopup(select);
    // `#2251`: the picker says which view is read; the search field says the
    // same view is what it searches. One render, so the two never disagree.
    deps.renderSearchScope?.();
  }

  // The picker's own pop-up (`#1550 thread-list-pins`): the native select's
  // menu cannot hold a pin button on each row, so a pointer press opens this
  // list instead — threads chronological in a scrollable pane, the fixed
  // options bigger and centred under them (`#1887`, owner thread 277). The
  // select stays the value's owner: choosing a row sets it and fires its
  // change, as a native pick does. Keyboard use keeps the native menu.
  let pickerPopup: HTMLElement | null = null;
  let pickerPopupMounted = false;
  // `#2071`: whether the popup stands above its button. A redraw while it
  // stands (the pin records landing, a fuller directory read) can grow it;
  // above the button that growth must move its top, never cover the button
  // the reader taps to close it.
  let pickerAbove = false;

  /** The push-pin glyph the pin buttons and the Pinned toggle wear. */
  function pinIcon(): SVGSVGElement {
    const anySvg = typeof document.querySelector === "function" ? document.querySelector("svg") : null;
    const ns = anySvg ? anySvg.namespaceURI : null;
    const svg = (ns ? document.createElementNS(ns, "svg") : document.createElement("svg")) as unknown as SVGSVGElement;
    svg.setAttribute("viewBox", "0 0 24 24");
    svg.setAttribute("class", "thread-pin-icon");
    svg.setAttribute("fill", "currentColor");
    svg.setAttribute("aria-hidden", "true");
    const path = (ns ? document.createElementNS(ns, "path") : document.createElement("path")) as unknown as SVGPathElement;
    path.setAttribute("d", "M16 9V4h1c.55 0 1-.45 1-1s-.45-1-1-1H7c-.55 0-1 .45-1 1s.45 1 1 1h1v5c0 1.66-1.34 3-3 3H4c-.55 0-1 .45-1 1s.45 1 1 1h7v6c0 .55.45 1 1 1s1-.45 1-1v-6h7c.55 0 1-.45 1-1s-.45-1-1-1h-1c-1.66 0-3-1.34-3-3z");
    svg.append(path);
    return svg;
  }

  function pinButton(choice: ThreadChoice, unread = ""): HTMLButtonElement {
    const pinned = threadIsPinned(choice);
    const button = document.createElement("button");
    button.setAttribute("type", "button");
    button.className = "thread-pin";
    button.append(pinIcon());
    button.setAttribute("aria-pressed", String(pinned));
    const label = bangAgent(choice) ? `@${bangAgent(choice)}` : threadName(choice, Infinity);
    button.setAttribute("aria-label", pinned ? `Unpin ${label}` : `Pin ${label}`);
    // `#1906`: the pin itself carries the thread's unread state, so a pinned thread
    // with waiting replies is marked where the owner looks for it.
    if (unread) button.setAttribute("data-unread-replies", unread);
    button.title = unread ? `${button.getAttribute("aria-label") || ""} (${unread})` : button.getAttribute("aria-label") || "";
    button.addEventListener("click", (event) => {
      event.stopPropagation();
      toggleThreadPin(choice);
    });
    return button;
  }

  // The popup's two parts (`#1887 vibe-talk-thread-picker-overhaul`, owner
  // thread 277): the threads in their own scrollable pane, chronological as
  // the messages stand (most recently modified at the bottom), and under
  // them the fixed options, bigger and centred where the thumb is. Built
  // once in `mountThreadPickerPopup`; `drawThreadPickerPopup` fills them.
  let pickerThreadsPane: HTMLElement | null = null;
  let pickerFixedBar: HTMLElement | null = null;

  // `#2071 vibe-talk-thread-picker-grid-toggle`: the last drawn popup's
  // signature. A redraw with nothing changed (a timeline poll landing while
  // the popup stands, a second open with the same threads) skips the DOM
  // rebuild entirely — rebuilding every row on open was the picker's local
  // share of the interface's unresponsiveness at phone speed.
  let pickerDrawnSignature = "";

  function drawThreadPickerPopup(select: HTMLSelectElement): void {
    if (!pickerPopup || !pickerThreadsPane || !pickerFixedBar) return;
    const current = viewChoiceOnScreen();
    const fixed: Array<[string, string]> = [["main", "Main"]];
    if (deps.threading()) {
      fixed.push(["flat", "All"]);
      if (deps.threadListOffered()) {
        fixed.push(["threads", "Thread list"]);
        if (deps.layoutFit()) fixed.push(["columns", "Two columns"]);
      }
    }
    if (deps.threading()) fixed.push(["transcripts", "Transcripts"]);
    pickerFixedBar.style.setProperty("--fixed-count", String(fixed.length));
    // Derive the thread rows once: the signature below and the build under
    // it read the same values, so a pin or an unread change still redraws.
    interface DrawnChoice { choice: ThreadChoice; pinned: boolean; unread: string; read: boolean; system: string | null; facts: string; slug: string; title: string; hue: string; label: string }
    const drawn: DrawnChoice[] = [];
    const state = pickerState();
    const view = pickerPageView(state);
    if (deps.threading()) {
      // `#2919 thread-picker-pinned-paging`: the current page's threads. The open
      // thread rides along off-page only unfiltered — under the Pinned filter an
      // unpinned open thread must not appear.
      const open = pickerFiltered(state) ? null : openThreadChoice();
      const listed = open && !view.choices.some((choice) => choice.id === open.id)
        ? [...view.choices, open] : view.choices;
      // Chronological, oldest at the top: the most recently modified thread
      // stands at the bottom of the pane, next to the fixed options. A pin
      // still marks its thread (and still toggles); it no longer reorders.
      const chronological = [...listed].sort((a, b) =>
        (Number.isFinite(a.at) ? a.at : 0) - (Number.isFinite(b.at) ? b.at : 0)
        || (a.id < b.id ? -1 : a.id > b.id ? 1 : 0));
      const tally = deps.replyTally();
      for (const choice of chronological) {
        const unread = deps.sideCardUnread(choice, tally);
        const serverHue = (choice.summary as { hue?: unknown } | null)?.hue;
        drawn.push({ choice, pinned: threadIsPinned(choice), unread,
          read: deps.threadIsRead(choice, unread), system: systemKind(choice), facts: threadFacts(choice as never) as string,
          slug: threadSlug(choice), title: threadTitle(choice),
          hue: typeof serverHue === "number" ? String(serverHue) : deps.threadHue(choice.id),
          label: threadLabel(choice, Infinity) });
      }
    }
    const signature = JSON.stringify([current, fixed, state.pinnedOnly, view.label, view.canBack,
      view.canForward, view.showPager, view.loading, view.failure, view.emptyText,
      typeof deps.readPinnedThreads === "function", drawn.map((d) =>
      [d.choice.id, d.pinned, d.unread, d.read, d.system, d.facts, d.slug, d.title, d.hue, d.label])]);
    if (signature === pickerDrawnSignature && pickerThreadsPane.childElementCount > 0) return;
    pickerDrawnSignature = signature;
    pickerFixedBar.replaceChildren(...fixed.map(([value, label]) => {
      const row = document.createElement("button");
      row.setAttribute("type", "button");
      row.className = "thread-picker-row thread-picker-fixed";
      row.setAttribute("role", "option");
      row.setAttribute("data-value", value);
      if (value === current) {
        row.setAttribute("aria-selected", "true");
        row.setAttribute("data-current", "");
      }
      row.textContent = label;
      row.addEventListener("click", () => choosePickerValue(select, value));
      return row;
    }));
    const rows: HTMLElement[] = [];
    if (deps.threading()) {
      // `#2919 thread-picker-pinned-paging`: the THREADS heading carries the
      // Pinned filter beside it and the pager under it, sticky with the heading
      // so both stay reachable while the pane scrolls.
      const heading = document.createElement("div");
      heading.className = "thread-picker-group";
      const groupRow = document.createElement("div");
      groupRow.className = "thread-picker-grouprow";
      const groupLabel = document.createElement("span");
      groupLabel.className = "thread-picker-grouplabel";
      groupLabel.textContent = "Threads";
      groupRow.append(groupLabel);
      if (typeof deps.readPinnedThreads === "function") {
        const toggle = document.createElement("button");
        toggle.setAttribute("type", "button");
        toggle.className = "thread-picker-pinned-toggle";
        toggle.setAttribute("aria-pressed", String(state.pinnedOnly));
        toggle.setAttribute("aria-label", state.pinnedOnly ? "Show all threads" : "Show only pinned threads");
        const toggleText = document.createElement("span");
        toggleText.className = "thread-picker-pinned-text";
        toggleText.textContent = state.pinnedOnly && state.pinnedTotal !== null
          ? `Pinned · ${state.pinnedTotal}` : "Pinned";
        toggle.append(pinIcon(), toggleText);
        toggle.addEventListener("click", () => togglePinnedFilter());
        groupRow.append(toggle);
      }
      heading.append(groupRow);
      if (view.showPager) {
        const pager = document.createElement("div");
        pager.className = "thread-picker-pager";
        const backButton = document.createElement("button");
        backButton.setAttribute("type", "button");
        backButton.className = "thread-picker-pagebutton";
        backButton.setAttribute("aria-label", "Older threads");
        backButton.textContent = "‹ Back";
        backButton.disabled = !view.canBack || Boolean(view.loading);
        if (view.loading) backButton.setAttribute("aria-busy", "true");
        backButton.addEventListener("click", () => { void pickerBack(); });
        const pageLabel = document.createElement("span");
        pageLabel.className = "thread-picker-pagelabel";
        pageLabel.setAttribute("role", "status");
        pageLabel.textContent = view.label;
        const forwardButton = document.createElement("button");
        forwardButton.setAttribute("type", "button");
        forwardButton.className = "thread-picker-pagebutton";
        forwardButton.setAttribute("aria-label", "Newer threads");
        forwardButton.textContent = "Forward ›";
        forwardButton.disabled = !view.canForward || Boolean(view.loading);
        forwardButton.addEventListener("click", () => pickerForward());
        pager.append(backButton, pageLabel, forwardButton);
        heading.append(pager);
      }
      rows.push(heading);
      for (const { choice, pinned, unread, read, system, facts, slug, title, hue, label } of drawn) {
        const row = document.createElement("div");
        row.className = "thread-picker-row thread-picker-thread";
        row.setAttribute("role", "option");
        row.setAttribute("data-value", `thread:${choice.id}`);
        row.style.setProperty("--thread-hue", hue);
        if (pinned) row.setAttribute("data-pinned", "");
        if (`thread:${choice.id}` === current) {
          row.setAttribute("aria-selected", "true");
          row.setAttribute("data-current", "");
        }
        // `#1906 vibe-talk-agent-replies-to-owner-root-not-surfaced`: a pinned (or any)
        // thread with replies the owner has not read says so on its picker row, beside
        // its pin, in the same words its thread card uses (`sideCardUnread`). Without
        // it, a pinned thread the owner works from shows nothing when an agent answers
        // inside it — the owner must open it to learn a reply exists.
        if (unread) row.setAttribute("data-unread-replies", unread);
        if (read) row.setAttribute("data-read", "");
        const openButton = document.createElement("button");
        openButton.setAttribute("type", "button");
        openButton.className = "thread-picker-open";
        if (facts) {
          const factsEl = document.createElement("span");
          factsEl.className = "thread-picker-facts";
          factsEl.textContent = facts;
          openButton.append(factsEl, document.createTextNode(" "));
        }
        if (slug) {
          const slugEl = document.createElement("strong");
          slugEl.className = "thread-picker-slug";
          slugEl.textContent = slug;
          openButton.append(slugEl, document.createTextNode(" "));
        }
        const titleEl = document.createElement("span");
        titleEl.className = "thread-picker-title";
        titleEl.textContent = title || (slug ? "" : "Thread");
        openButton.append(titleEl);
        // `#3469`: marked in the picker too, and `data-read` above is what
        // dims a row to 0.6 — `threadIsRead` never sets it for infrastructure.
        openButton.append(document.createTextNode(" "), systemChip());
        openButton.setAttribute("aria-label", unread ? `${label}, ${unread}` : label);
        openButton.addEventListener("click", () => choosePickerValue(select, `thread:${choice.id}`));
        row.append(pinButton(choice, unread), openButton);
        // After the append, where the dress can find the chip in the row.
        dressSystemMark(row, system);
        if (unread) {
          const badge = document.createElement("span");
          badge.className = "thread-picker-unread";
          badge.textContent = unread;
          row.append(badge);
        }
        rows.push(row);
      }
      // `#2919`: the pane's own word for a page still loading, a read that
      // failed (the standing rows stay, with a way to retry), or a filter with
      // nothing in it.
      const noteText = view.failure
        || (view.loading
          ? (view.loading === "pinned" ? "Loading pinned threads…" : "Loading older threads…")
          : view.emptyText);
      if (noteText) {
        const note = document.createElement("div");
        note.className = "thread-picker-note";
        const words = document.createElement("span");
        words.textContent = noteText;
        note.append(words);
        if (view.failure) {
          const retry = document.createElement("button");
          retry.setAttribute("type", "button");
          retry.className = "thread-picker-retry";
          retry.textContent = "Retry";
          retry.addEventListener("click", () => {
            state.failure = "";
            if (pickerFiltered(state)) void loadPinnedPage(state, state.pagePinned, true);
            else void pickerBack();
          });
          note.append(retry);
        }
        rows.push(note);
      }
    }
    // A redraw while the popup stands (a pin toggled, a directory read
    // landed) keeps the reader's place in the pane: at the bottom it stays
    // at the bottom (the pane commonly grows just after opening, when the
    // directory read lands fuller rows than the store first drew), and
    // anywhere else the place is restored once the new rows have been laid
    // out (reading `scrollHeight` makes the browser do it — restoring into
    // a still-empty pane would be clamped to the top and stay there).
    // Opening afresh starts at the bottom, in `mountThreadPickerPopup`.
    const hold = pickerThreadsPane.scrollTop;
    const atBottom = hold + pickerThreadsPane.clientHeight >= pickerThreadsPane.scrollHeight - 2;
    pickerThreadsPane.replaceChildren(...rows);
    const max = Math.max(0, pickerThreadsPane.scrollHeight - pickerThreadsPane.clientHeight);
    // `#2919`: a page turn lands where reading continues across the boundary —
    // Back at the new page's bottom, Forward at its top. Any other redraw
    // keeps the reader's place as it always has.
    if (pickerScrollIntent) {
      pickerThreadsPane.scrollTop = pickerScrollIntent === "bottom" ? max : 0;
      pickerScrollIntent = null;
    } else {
      pickerThreadsPane.scrollTop = atBottom ? max : Math.min(hold, max);
    }
    if (!pickerPopup.hidden && pickerAbove) {
      const rect = select.getBoundingClientRect();
      pickerPopup.style.top = `${Math.max(8, rect.top - pickerPopup.offsetHeight - 4) + window.scrollY}px`;
    }
  }

  function choosePickerValue(select: HTMLSelectElement, value: string): void {
    closeThreadPickerPopup();
    if (select.value === value) return;
    select.value = value;
    select.dispatchEvent(new Event("change", { bubbles: true }));
  }

  function closeThreadPickerPopup(): void {
    if (pickerPopup) pickerPopup.hidden = true;
  }

  function mountThreadPickerPopup(select: HTMLSelectElement): void {
    if (pickerPopupMounted) return;
    pickerPopupMounted = true;
    const popup = document.createElement("div");
    popup.className = "thread-picker-popup";
    popup.setAttribute("role", "listbox");
    popup.setAttribute("aria-label", "view");
    popup.hidden = true;
    // `#2071`: an explicit close, named and focusable, beside the pane's
    // heading — outside taps and Escape already close, but neither is
    // discoverable on a phone.
    const head = document.createElement("div");
    head.className = "thread-picker-head";
    const headLabel = document.createElement("span");
    headLabel.className = "thread-picker-headlabel";
    headLabel.textContent = "View";
    const closeButton = document.createElement("button");
    closeButton.setAttribute("type", "button");
    closeButton.className = "thread-picker-close";
    closeButton.setAttribute("aria-label", "Close thread picker");
    closeButton.textContent = "×";
    closeButton.addEventListener("click", () => {
      closeThreadPickerPopup();
      select.focus();
    });
    head.append(headLabel, closeButton);
    const pane = document.createElement("div");
    pane.className = "thread-picker-threads";
    const bar = document.createElement("div");
    bar.className = "thread-picker-fixedbar";
    popup.append(head, pane, bar);
    document.documentElement.append(popup);
    pickerPopup = popup;
    pickerThreadsPane = pane;
    pickerFixedBar = bar;
    select.addEventListener("pointerdown", (event?: PointerEvent) => {
      if (select.disabled) return;
      if (event && typeof event.preventDefault === "function") event.preventDefault();
      // `#2071`: the toolbar button toggles. A second tap closes and stops
      // here — the document handler below ignores the select itself, so
      // this same tap cannot reopen what it just closed.
      if (!popup.hidden) {
        closeThreadPickerPopup();
        return;
      }
      // Ensuring the pins can notice a swap and forget nested here
      // (`#3469`); a picker the forget just put away isn't reopened
      // over the cleared page, and its filter isn't refetched.
      const stands = capture();
      const stood = stands();
      ensureThreadPins();
      // A picker already refused still opens empty; only a forget
      // this press ran nested in itself stops the draw.
      if (stood && !stands()) return;
      drawThreadPickerPopup(select);
      // `#2919`: reopening with the filter kept on draws the kept page at once
      // and refetches it behind the draw, so pins changed on another device
      // show without a blank pane.
      const state = pickerState();
      if (pickerFiltered(state)) void loadPinnedPage(state, state.pagePinned, true);
      if (stood && !stands()) return;
      const rect = select.getBoundingClientRect();
      popup.hidden = false;
      popup.style.width = "min(560px, calc(100vw - 16px))";
      const height = popup.offsetHeight;
      const viewWidth = document.documentElement.clientWidth;
      const viewHeight = document.documentElement.clientHeight;
      const below = rect.bottom + 4;
      pickerAbove = below + height > viewHeight;
      const top = below + height <= viewHeight ? below : Math.max(8, rect.top - height - 4);
      popup.style.top = `${top + window.scrollY}px`;
      popup.style.left = `${Math.max(8, Math.min(rect.left, viewWidth - popup.offsetWidth - 8)) + window.scrollX}px`;
      // Opens at the bottom of the thread pane: the most recently modified
      // thread, beside the fixed options (`#1887`, owner thread 277).
      pane.scrollTop = pane.scrollHeight;
    });
    document.addEventListener("pointerdown", (event) => {
      if (popup.hidden) return;
      const target = event.target as Node;
      if (!popup.contains(target) && target !== select) closeThreadPickerPopup();
    });
    document.addEventListener("keydown", (event) => {
      if (event.key === "Escape" && !popup.hidden) {
        closeThreadPickerPopup();
        select.focus();
      }
    });
  }

  function renderThreadHeading(): unknown {
    if (deps.side()) return deps.inColumn(deps.mainColumn(), renderThreadHeading);
    if (deps.selection().view !== "thread") return undefined;
    deps.paintCard(leftEl("thread-card"), openThreadChoice() as ThreadChoice, deps.replyTally());
    const back = leftEl("thread-back");
    const says = threadBackTitle();
    if (back.getAttribute("title") !== says) back.setAttribute("title", says);
    return undefined;
  }

  function threadBackTitle(): string {
    const to = deps.selection().origin === "list" && !deps.threadListOffered() ? deps.defaultChannelView() : deps.selection().origin;
    if (to === "list") return "Back to the thread list";
    if (to === "flat") return "Back to All";
    if (to === "threads") return "Back to the Threads list";
    return "Back to Main";
  }

  function onThreadSelect(): unknown {
    const value = String((el("thread-select") as HTMLSelectElement).value);
    if (value === "transcripts") {
      if (deps.openTranscripts) deps.openTranscripts();
      return undefined;
    }
    // As the view chords have it (`#3359` review): a chosen view puts a
    // waiting reply down, while two columns and a thread keep it
    // waiting through the close. Asking here decided a thread by the
    // layout being left — with Main on the reply docked among the
    // uncovered cards and opening the thread put that docked reply
    // away for good, and with Main off it waited — so the destination
    // asks below, once it has drawn, as `chooseView` does for columns.
    // Held whether Transcripts stands or not: leaving the list redraws
    // Main in sight before a thread is shown either way. The scope is
    // below, over the close and the destination together.
    const choose = (): unknown => {
      if (deps.transcriptsOpen && deps.transcriptsOpen() && deps.closeTranscripts) {
        deps.closeTranscripts(value === "columns" || value.startsWith("thread:") ? "keep" : "down");
      }
      if (VIEW_CHOICES.some(([view]) => view === value)) {
        deps.chooseView(value);
        return undefined;
      }
      if (!value.startsWith("thread:")) return undefined;
      const id = value.slice("thread:".length);
      // `#410 inline-reply-editor` promises the reply again as soon as
      // its message is drawn, and this thread may be what draws it. The
      // thread destinations below hold it through their transition
      // (`#3359` review), nested in this picker's scope. The thread
      // already standing redraws nothing and opens nowhere, and the
      // scope's own ask as it ends covers it, empty box letting go
      // included.
      if (!deps.layoutColumns() && !deps.layoutThreadList() && deps.selection().view === "thread" && String(deps.selection().threadId) === id) {
        return undefined;
      }
      // `#2919`: a pinned thread the store does not hold opens with the summary
      // the pinned route fetched for it.
      const summary = deps.currentCanon().threads.find((held) => String((held as { id: unknown }).id) === id)
        || pickerState().pinnedById.get(id) || null;
      if (deps.layoutThreadList()) return deps.openThreadFromList(id, summary);
      const opened = openThread(id, summary);
      renderThreadSelect();
      return opened;
    };
    // One scope over the close and the destination (`#3359` review): the
    // close alone held nothing the destination could release, and a counted
    // hold needs the caller that spans both. A view chosen outright isn't
    // scoped, since it puts the reply down rather than asking for it.
    return value === "columns" || value.startsWith("thread:") ? holdingPendingReply(choose) : choose();
  }

  /**
   * Read the thread list behind its cards, at most once a minute.
   * Answers whether the credential it captured still stands, so a
   * caller arming a timer behind it can tell a read that lost its
   * token from one that merely had nothing to do (`#3469`).
   */
  async function refreshThreadDirectory(): Promise<boolean> {
    const channel = String(deps.selectedChannelId());
    if (!deps.threading() || !channel || deps.currentCanon().scope) return true;
    if (threadDirectoryInFlight.isFor(channel)) return true;
    if (Date.now() - (threadDirectoryReadAt.get(channel) || 0) < THREAD_DIRECTORY_REFRESH_MS) return true;
    // The capture first (`#3469`): taking it is what can notice
    // another tab's swap and run the forget, generation included, and
    // asking it at the landing is what notices a swap nothing captured
    // during the read. The generation alone couldn't, since an
    // unnoticed swap never moved it -- the client's last stands check
    // and this landing aren't one step, so the old list folded and
    // saved scoped to the replacement.
    const stands = capture();
    if (!stands()) return false;
    threadDirectoryInFlight.begin(channel);
    const generation = directoryGeneration;
    const standing = (): boolean => generation === directoryGeneration && stands();
    threadDirectoryReadAt.set(channel, Date.now());
    const base = `/api/v1/channels/${encodeURIComponent(channel)}/timeline?view=threads&limit=${deps.pageLimit}` +
      "&reason=side";
    const cover = deps.currentCanon().channel === channel ? deps.currentCanon().views.get(deps.threadsViewKey()) : null;
    let sent = cover && cover.live && cover.newest && deps.currentComplete() !== false &&
      Date.now() - (cover.fullAt || 0) < deps.reconcileMs() ? cover.newest : null;
    try {
      let payload: unknown;
      // `#2293`: one bounded retry of the read itself. This read is what a
      // picker touch asks for; a transient failure (a network blip, a
      // gateway's non-JSON error page) used to be swallowed below into
      // `threadListFailures` with nothing retrying while the picker stood
      // open, so one unlucky touch left older threads un-offered until a
      // later re-touch. The second failure still surfaces exactly as the
      // first would have; the cursor-refusal fallback is untouched.
      for (let attempt = 0; ; attempt++) {
        try {
          try {
            payload = await deps.fetchTimeline(sent ? `${base}&after=${encodeURIComponent(sent as string)}` : base);
          } catch (error) {
            if (!sent || !deps.isCursorRefusal(error)) throw error;
            if (cover && cover.newest === sent) cover.newest = null;
            sent = null;
            payload = await deps.fetchTimeline(base);
          }
          break;
        } catch (error) {
          // `#3207`: the retry is for blips; a timeout re-asked at once is 2x the bound.
          // A generation the toggle ended gets no retry either (`#3469` review):
          // its answer would land nothing, so the second read is spent for nobody.
          if (attempt >= 1 || !standing() ||
              (error as { timedOut?: boolean }).timedOut) throw error;
        }
      }
      if (!standing() || String(deps.selectedChannelId()) !== channel) return stands();
      // `#1986`: envelope facts on the same answer: a moved thread-pin revision re-reads the
      // pin records; the channel summary feeds the picker's Thread list label below.
      const revision = (payload as { thread_pins_revision?: unknown }).thread_pins_revision;
      if (typeof revision === "number" && revision !== threadPinsRevisionSeen) {
        const first = threadPinsRevisionSeen === null;
        threadPinsRevisionSeen = revision;
        if (!first && pinChannel === channel) {
          pinChannel = "";
          ensureThreadPins();
        }
      }
      // Ensuring the pins doesn't look like a request, but its read
      // goes through the central client, so its capture runs
      // synchronously and can run the whole forget nested inside this
      // landing (`#3469`). Nothing below may then take the summary,
      // fold the old threads into the store the clear just opened,
      // stamp the list landed, or save it into the replacement's
      // cache envelope. Asked whatever the revision did, since a swap
      // in the same stretch needs no pin read to be real.
      if (!standing()) return stands();
      const said = (payload as { channel_summary?: unknown }).channel_summary;
      channelSummarySeen = said && typeof said === "object" ? said as { unread_reply_count?: unknown } : channelSummarySeen;
      if (sent && (payload as { delta?: boolean }).delta) {
        if (!deps.foldTimelineDelta(payload, sent as string, "threads", null)) return stands();
      } else {
        const notice = (payload as { notice?: unknown }).notice;
        if (typeof notice === "string" && notice) listNotices.set(channel, notice);
        else listNotices.delete(channel);
        deps.foldTimelinePage(payload, false, "threads", null);
        if (!deps.refreshFailed(payload) || (payload as { next_before?: string }).next_before) noteNewestThreadPage(channel, payload as { has_more?: boolean; next_before?: string });
      }
      // `#2843`: a dated list landed nothing new, so it stamps neither the
      // landed time nor the minute's throttle: with the stream detached the
      // next ask must not wait out a throttle the copy's answer earned.
      if (deps.refreshFailed(payload)) threadDirectoryReadAt.delete(channel);
      else noteThreadListLanded(channel);
      deps.saveChannelScope();
      // The save asks whose screen it is, so it too can run the forget.
      if (!standing()) return stands();
      renderThreadSelect();
      renderThreadHeading();
      // `#1985`: the summaries this read brought are what the mounted rows'
      // Thread chips paint from; repaint them in this same pass instead of
      // leaving a bare Thread label until the next timeline poll.
      if (deps.renderChannelRows) deps.renderChannelRows();
      deps.syncUnreadReplies();
    } catch (_error) {
      if (!standing()) return stands();
      threadDirectoryReadAt.delete(channel);
      if (String(deps.selectedChannelId()) === channel) {
        threadListFailures.set(channel, (_error as { network?: boolean })?.network ? "offline" : "failed");
        deps.renderSideFreshness();
      }
    } finally {
      // Only this generation's read may clear the mark: a forgotten one would otherwise let
      // a second read of the same channel start beside the read that replaced it.
      if (generation === directoryGeneration) threadDirectoryInFlight.end(channel);
    }
    return stands();
  }

  /**
   * The drill-in anchor of the message on `row`, measured before navigating (`#1818
   * vibe-talk-thread-drill-in-keeps-anchor`): its id, and its top on the screen (its
   * viewport top) — the screen's measure, not the scroll container's, because the thread
   * it opens puts a header card above the scroller. If the message is the thread's root,
   * its id is the root's, and the root is what the thread anchors. Only a drill-in from a
   * message row measures one; the picker, the cards and the unread chip (which promises
   * the first unread reply) open a thread with no anchor and land as they always have.
   */
  function drillAnchorFor(row: HTMLElement, message: Message): { id: string; top: number } {
    return { id: String(message.id), top: row.getBoundingClientRect().top };
  }

  function openThread(id: unknown, summary: unknown = null, drill: { id: string; top: number } | null = null): unknown {
    if (!deps.threading() || !id) return;
    // The shared seam every way into a thread takes (`#3359` review):
    // a badge, a chip, a drill-in, the picker and a sent card alike.
    // The list and the right column hold and ask in their own acts;
    // one column does it here, since clearing Pinned in the view change
    // redraws the list being left before the thread stands. A thread
    // with nothing to draw yet is left ready for its read's redraw.
    if (deps.layoutColumns()) return deps.selectSideThread(String(id), summary);
    if (deps.layoutThreadList()) return deps.openThreadFromList(String(id), summary);
    return holdingPendingReply(() =>
      deps.changeChannelView("thread", String(id), summary, null, null, drill));
  }

  function closeThread(): unknown {
    if (deps.side()) return deps.layoutColumns() ? deps.closeSideThread() : undefined;
    if (deps.selection().view !== "thread") return;
    // The way back asks at once too (`#3359` review): All put back from
    // held rows redraws nothing that asks, so a reply the thread kept
    // waiting came back only on the next poll, where the layout's own
    // settle gave it back immediately on every other return. Holding
    // first keeps clearing Pinned in the thread from docking it en route.
    return holdingPendingReply(() => deps.selection().origin === "list"
      ? (deps.threadListOffered() ? deps.setLayout("list", true) : deps.changeChannelView(deps.defaultChannelView()))
      : deps.changeChannelView(deps.selection().origin));
  }

  // `#3207`: the column's pending state mirrored, not a second protocol — each
  // cursor fact holds only while it is still the list's cursor.
  interface ThreadPages { channel: string; cursor: string | null; loading: boolean; failed: boolean; error: string; generation: number; pendingAt: string | null; walkEndedAt: string | null; walkEndedOk: boolean; emptyAt?: string | null; emptySteps?: number }
  const threadPages: ThreadPages = { channel: "", cursor: null, loading: false, failed: false, error: "", generation: 0, pendingAt: null, walkEndedAt: null, walkEndedOk: false };

  function olderThreadsPending(): boolean {
    return threadPages.channel === String(deps.selectedChannelId()) &&
      threadPages.cursor !== null && threadPages.pendingAt === threadPages.cursor;
  }

  function threadPagesFor(channel: string): ThreadPages {
    if (threadPages.channel !== channel) {
      Object.assign(threadPages, { channel, cursor: null, loading: false, failed: false, error: "", pendingAt: null, walkEndedAt: null, walkEndedOk: false });
      threadPages.generation += 1;
    }
    return threadPages;
  }

  function noteNewestThreadPage(channel: string, payload: { has_more?: boolean; next_before?: string }): void {
    const pages = threadPagesFor(channel);
    const next = payload.has_more === true ? payload.next_before || null : null;
    if (!pages.cursor || !next) pages.cursor = next;
  }

  function olderThreadsToRead(): boolean {
    const channel = String(deps.selectedChannelId());
    return olderThreadsOnServer() || (threadPages.channel === channel && threadPages.cursor !== null);
  }

  async function loadOlderThreads(): Promise<void> {
    const channel = String(deps.selectedChannelId());
    if (!deps.threading() || !channel || deps.currentCanon().scope) return;
    const stands = capture();
    if (!stands()) return;
    const pages = threadPagesFor(channel);
    if (pages.loading || (pages.cursor !== null && pages.pendingAt === pages.cursor)) return;
    const generation = ++pages.generation;
    Object.assign(pages, { loading: true, failed: false, error: "", walkEndedAt: null, walkEndedOk: false });
    deps.renderSideColumn();
    const base = `/api/v1/channels/${encodeURIComponent(channel)}/timeline?view=threads&limit=${deps.pageLimit}`;
    // The capture beside the generation (`#3469`): an unnoticed swap
    // moved neither, and the retake timer asks this too, so a walk
    // the swap overtook arms nothing and retakes nothing.
    const stale = (): boolean => generation !== pages.generation || String(deps.selectedChannelId()) !== channel || !stands();
    try {
      if (!pages.cursor) {
        const newest = await deps.fetchTimeline(`${base}&reason=threads`) as { has_more?: boolean; next_before?: string };
        if (stale()) return;
        deps.foldTimelinePage(newest, false, "threads", null);
        threadDirectoryReadAt.set(channel, Date.now());
        noteThreadListLanded(channel);
        noteNewestThreadPage(channel, newest);
      }
      if (pages.cursor) {
        const sent = pages.cursor;
        const older = await deps.fetchTimeline(`${base}&reason=older&before=${encodeURIComponent(sent)}`) as { has_more?: boolean; next_before?: string; messages?: unknown[]; threads?: unknown[]; older_pending?: boolean };
        if (stale()) return;
        // `#3207`: the column's exact predicate. Pending keeps the cursor and
        // waits on the event or the recheck; backed off is a failure the reader
        // can retry knowingly. A kept page is consumptive, so a retake may
        // re-pend — that is this same branch again, not corruption.
        if (older.next_before === sent && older.has_more === true &&
            (older.messages || []).length === 0 && (older.threads || []).length === 0) {
          const unmarked = older.older_pending !== true && !deps.refreshFailed(older);
          const pending = older.older_pending === true || (unmarked && emptyOlderRetry(pages, sent));
          const retake = (delay: number): void => {
            deps.clock.setTimeout(() => {
              if (stale() || pages.channel !== channel || pages.cursor !== sent || pages.pendingAt !== sent) return;
              pages.pendingAt = null;
              void deps.guardQuietly(loadOlderThreads)();
            }, delay);
          };
          if (pending && pages.walkEndedAt === sent) {
            const brought = pages.walkEndedOk;
            pages.walkEndedAt = null;
            pages.walkEndedOk = false;
            pages.pendingAt = brought ? sent : null;
            if (brought) retake(0);
            else { pages.failed = true; pages.error = "the server's walk back failed and it is backing off"; }
          } else if (pending) {
            pages.pendingAt = sent;
            retake(unmarked ? OLDER_EMPTY_RECHECK_MS : deps.streamAttached() ? OLDER_RECHECK_ATTACHED_MS : OLDER_RECHECK_UNATTACHED_MS);
          } else {
            pages.pendingAt = null;
            pages.failed = true;
            pages.error = "the server's walk back failed and it is backing off";
          }
        } else {
          pages.pendingAt = null;
          if (pages.walkEndedAt === sent) { pages.walkEndedAt = null; pages.walkEndedOk = false; }
          deps.foldTimelinePage(older, true, "threads", null);
          pages.cursor = older.has_more === true ? older.next_before || null : null;
        }
      }
    } catch (error) {
      if (stale()) return;
      pages.failed = true;
      pages.error = ((error as { detail?: string; message?: string })?.detail || (error as { message?: string })?.message) || "the server did not answer";
    } finally {
      if (!stale()) pages.loading = false;
    }
    if (stale()) return;
    renderThreadSelect();
    renderThreadHeading();
    deps.renderSideColumn();
  }

  /** `#3207`: the `older` event for this list's step, as the column takes its own. */
  function takeOlderEvent(event: { channel_id?: unknown; view?: unknown; thread_id?: unknown; before?: unknown; ok?: unknown }): void {
    if (event.view !== "threads" || typeof event.before !== "string") return;
    if (!capture()()) return;
    const pages = threadPages;
    if (pages.channel !== String(event.channel_id) || pages.channel !== String(deps.selectedChannelId())) return;
    if (pages.cursor !== event.before) return;
    if (pages.pendingAt !== event.before) {
      if (pages.loading) { pages.walkEndedAt = event.before; pages.walkEndedOk = event.ok === true; }
      return;
    }
    pages.pendingAt = null;
    if (event.ok === true) {
      void deps.guardQuietly(loadOlderThreads)();
    } else {
      pages.failed = true;
      pages.error = "the server's walk back failed and it is backing off";
      renderThreadSelect();
      deps.renderSideColumn();
    }
  }

  /**
   * A thread list landed behind a dated answer (`#2848 cache-miss-at-once`): fold its
   * summaries and way back exactly as the list read that brought them would have, and
   * redraw the list surfaces — no further request. The summaries' roots arrived as
   * message events just before it.
   */
  function takeThreadsEvent(event: unknown): void {
    const landed = event as {
      channel_id?: unknown; threads?: unknown; next_before?: unknown;
      has_more?: unknown; observed_ms?: unknown;
    } | null;
    if (!landed || String(landed.channel_id) !== String(deps.selectedChannelId())) return;
    if (!Array.isArray(landed.threads)) return;
    const stands = capture();
    if (!stands()) return;
    const generation = directoryGeneration;
    const standing = (): boolean => generation === directoryGeneration && stands();
    const payload = {
      messages: [],
      threads: landed.threads,
      thread: null,
      has_threads: true,
      has_more: landed.has_more === true,
      next_before: typeof landed.next_before === "string" ? landed.next_before : null,
      observed_ms: typeof landed.observed_ms === "number" ? landed.observed_ms : null,
      dismissed: [...((deps.currentCanon() as { dismissed?: Set<string> }).dismissed ?? [])],
    };
    deps.foldTimelinePage(payload, false, "threads", null);
    noteNewestThreadPage(String(landed.channel_id), {
      has_more: payload.has_more,
      next_before: typeof landed.next_before === "string" ? landed.next_before : undefined,
    });
    noteThreadListLanded(String(landed.channel_id));
    listNotices.delete(String(landed.channel_id));
    // `#2919`: the copy now holds this list, so fetched pinned pages may miss a
    // pinned thread it brought; refetch them while the filter stands open.
    // Invalidating can refetch the open filter, and that capture can
    // forget nested here (`#3469`): the fold above went with the
    // clear, and the save and the draw of this payload must not put
    // it back under the replacement. The save can forget the same way.
    invalidatePinnedPages();
    if (!standing()) return;
    deps.saveChannelScope();
    if (!standing()) return;
    renderThreadSelect();
    renderThreadHeading();
    deps.renderSideColumn();
    if (deps.renderChannelRows) deps.renderChannelRows();
    deps.syncUnreadReplies();
    deps.drawThreadsPage?.(payload);
  }

  function forgetReadState(how: "toggle" | "credential" = "toggle"): void {
    // The generation first, whichever forget this is: a directory read, a walk and
    // a pin load already on the wire all belong to what is about to go.
    directoryGeneration += 1;
    pinLoadInFlight = "";
    threadDirectoryInFlight.clear();
    threadDirectoryReadAt.clear();
    threadListFailures.clear();
    listNotices.clear();
    threadListLandedAt.clear();
    channelSummarySeen = null;
    // This turn's index was built from a store the toggle has just purged or is about to refill.
    indexThisTurn = null;
    Object.assign(threadPages, { channel: "", cursor: null, loading: false, failed: false, error: "",
      pendingAt: null, walkEndedAt: null, walkEndedOk: false, emptyAt: null, emptySteps: 0 });
    threadPages.generation += 1;
    pickerScrollIntent = null;
    pickerDrawnSignature = "";
    // Every channel, not only the open one: a pinned page fetched under the old flag would
    // otherwise stand for a channel the reader comes back to. Fresh state objects, so a page
    // still on the wire fills the one nobody holds any more.
    if (how === "credential") {
      // Records, revision and picker places whole, and the popup put away with its
      // rows: reopening Pinned used to draw the kept page first, beside a failure
      // note about the very token that had just been refused.
      pinRecords = new Map();
      pinChannel = "";
      threadPinsRevisionSeen = null;
      pickerStates.clear();
      closeThreadPickerPopup();
      pickerThreadsPane?.replaceChildren();
      pickerFixedBar?.replaceChildren();
      return;
    }
    for (const [channel, state] of pickerStates) {
      pickerStates.set(channel, { pinnedOnly: state.pinnedOnly, pageAll: 1, pagePinned: 1,
        pinnedPages: new Map(), pinnedById: new Map(), pinnedTotal: null, loading: "", failure: "" });
    }
    // `#3469` review: a synced toggle can move while the Pinned popup stands open —
    // the reader's own can't, since reaching Settings closes it — and nothing else
    // would read this channel's filter again until they reopened it. Page 1, not the
    // kept page, because the loop just reset it: a toggle asks a new question, where
    // a pin changing doesn't. Looked up rather than made, so a toggle with no channel
    // selected invents no state for "".
    const open = pickerStates.get(String(deps.selectedChannelId()));
    if (open) refetchOpenPinnedFilter(open);
  }

  function olderThreadsFailure(): string {
    if (threadPages.channel !== String(deps.selectedChannelId()) || !threadPages.failed) return "";
    return `Could not load older threads: ${threadPages.error.replace(/[.\s]+$/, "")}.`;
  }

  /**
   * What a card was built from, stamped on it as built (`#1839`): the summary without
   * its server version (`observed_ms` is restamped on every serve, as on a message),
   * and the counts and read state the tally gave it. A card whose stamp still matches
   * is the card that would be built, so a refresh that changed nothing keeps its node.
   */
  type CardStamp = string;
  const cardStampOf = (row: HTMLElement): CardStamp | undefined =>
    (row as { cardStamp?: CardStamp }).cardStamp;
  const versionless = (value: unknown): string =>
    JSON.stringify(value, (key, held) => (key === "observed_ms" ? undefined : held)) || "";

  function threadCards(summaries: readonly unknown[]): HTMLElement[] {
    const tally = deps.replyTally();
    // Keyed reuse (`#1839`): the cards now on the list, by thread, stand for a summary
    // whose stamp still matches; the rest are built as before. Gone threads' cards are
    // left out of the answer, and the caller's replaceChildren drops them.
    const held = new Map<string, HTMLElement[]>();
    const list = el("thread-list");
    if (list) {
      for (const row of [...list.children]) {
        const id = row.getAttribute("data-context-id");
        if (!id) continue;
        const rows = held.get(id);
        if (rows) rows.push(row as HTMLElement);
        else held.set(id, [row as HTMLElement]);
      }
    }
    const all = deps.withPendingThreads(summaries).map((summary: unknown) => {
      const id = String((summary as { id: unknown }).id);
      const candidates = held.get(id);
      const row = candidates ? candidates.shift() : undefined;
      if (row && cardStampOf(row) === cardStamp(summary, tally)) return row;
      return threadCard(summary, tally);
    });
    return all;
  }

  /** The stamp of the card `summary` would build now, from its summary and the tally. */
  function cardStamp(summary: unknown, tally: unknown): CardStamp {
    const id = String((summary as { id: unknown }).id);
    const choice = threadChoice(id, summary as never);
    const unread = deps.sideCardUnread(choice, tally);
    const size = deps.cardMessageCount(choice, tally);
    return [versionless(summary), unread, deps.sideCardReplies(choice, tally),
      size.messages, size.exact, deps.threadIsRead(choice, unread), bindingKey(choice.binding)].join("|");
  }

  function threadCard(summary: unknown, tally: unknown): HTMLElement {
    const held = summary as { id: unknown };
    const id = String(held.id);
    const choice = threadChoice(id, summary as never);
    const row = document.createElement("li");
    row.className = "thread-card";
    row.setAttribute("data-context-id", id);
    row.style.setProperty("--thread-hue", deps.threadHue(held.id));
    const button = document.createElement("button");
    button.className = "thread-open";
    button.setAttribute("type", "button");
    const title = document.createElement("strong");
    title.textContent = threadSlug(choice) || threadTitle(choice) || "Thread";
    const said = threadWords(choice).said;
    const view = deps.cardView(choice);
    const first = view.mode === "name" ? "" : view.text;
    const about = document.createElement("span");
    about.className = "thread-card-text";
    about.textContent = said || (first.replace(/\s+/g, " ") === title.textContent ? "" : first);
    button.append(title, about);
    button.addEventListener("click", () => deps.toggleLitCard(id, row));
    const unread = deps.sideCardUnread(choice, tally);
    if (deps.threadIsRead(choice, unread)) row.setAttribute("data-thread-read", "");
    const open = deps.cardOpener("thread-card", deps.sideCardReplies(choice, tally), unread,
      deps.inThisColumn(() => deps.guardQuietly(() => deps.enterCard(id, summary, row))()), choice.binding);
    // `#2812`: marker and chip in one non-wrapping foot. Unbound, the foot is the chip's
    // own box (today's geometry); bound, it grows and the row answers presses outside
    // either button (the line-1 band included), as the side card's row does.
    const foot = document.createElement("span");
    foot.className = "thread-card-foot";
    if (choice.binding) {
      row.setAttribute("data-binding", "");
      foot.append(deps.bindingMarker("thread-card", choice.binding));
      row.addEventListener("click", (event) => {
        const at = event && event.target;
        if (at && (nodeWithin(button, at) || nodeWithin(open, at))) return;
        deps.toggleLitCard(id, row);
      });
    }
    // `#3469`: in the foot beside the replies chip, where this card's facts
    // stand. The card's stamp stringifies the whole summary, so a
    // classification change already builds it again.
    foot.append(systemChip(), open);
    row.append(button, foot);
    dressSystemMark(row, systemKind(choice));
    const size = deps.cardMessageCount(choice, tally);
    (row as { cardMessages?: number }).cardMessages = size.messages;
    (row as { cardMessagesExact?: boolean }).cardMessagesExact = size.exact;
    deps.paintLitCard(row, id);
    deps.searchable(row, choice.binding ? `${title.textContent || ""} @${choice.binding.agent}` : title.textContent || "");
    (row as { cardStamp?: CardStamp }).cardStamp = cardStamp(summary, tally);
    return row;
  }

  function addThreadDecoration(meta: HTMLElement, message: Message, row: HTMLElement, everyThread: boolean = false): void {
    // Every row's build passes through here: note the view it is built for, so a redraw for
    // another view builds it again rather than keep what this view put on it (`patchRows`).
    noteRowBuilt(row, deps.selection().view);
    // `#1976 vibe-talk-client-perf`: settled as chipless until the chip below is
    // made, so a full pass over the list reads the reference (`threadRepliesChipOf`)
    // instead of walking every row that has no chip to find.
    (row as { threadRepliesChip?: HTMLElement | null }).threadRepliesChip = null;
    const id = threadOf(message as never);
    if (!deps.threading() || !id || (deps.selection().view === "thread" && !everyThread) || id === deps.currentCanon().scope) return;
    const badge = document.createElement("button");
    badge.className = "thread-badge";
    badge.setAttribute("type", "button");
    const replies = deps.threadReplyCount(id, message);
    // `#1819 vibe-talk-thread-button-shows-slug`: the filed slug the badge shows with room —
    // the summary's `display_name`, else the root's own, else the stored root's, held to slug
    // shape by `filedThreadSlug` (the same filed name #1796 joins onto `:thread:` refs).
    const canon = deps.currentCanon();
    const summary = canon.threads.find((held) => String((held as { id: unknown }).id) === id) as { display_name?: unknown } | undefined;
    const ownName = (message as { thread?: { display_name?: unknown } | null }).thread?.display_name;
    let slug = filedThreadSlug(summary?.display_name, ownName);
    if (!slug) {
      const root = canon.messages.find((held) => threadOf(held as never) === id
        && (held as { thread?: { is_root?: unknown } | null }).thread?.is_root === true);
      slug = filedThreadSlug((root as { thread?: { display_name?: unknown } | null } | undefined)?.thread?.display_name);
    }
    deps.paintThreadBadge(badge, id, replies, deps.unansweredRoot(message, replies, 0, null), slug);
    badge.addEventListener("click", deps.inThisColumn(() => deps.guardQuietly(() => {
      if (row.hasAttribute("data-main-row")) return deps.openReplyFromRow(row);
      return badge.getAttribute("data-thread-state") === "start" ? deps.startThread(id) : openThread(id, null, drillAnchorFor(row, message));
    })()));
    deps.sayRowShortcut(badge, "thread-badge");
    meta.append(badge);
    (row as { threadBadge?: HTMLElement }).threadBadge = badge;
    const thread = (message as { thread?: { is_root?: boolean } }).thread;
    if (thread && thread.is_root) {
      const { count, exact } = gatherCount(id, message);
      if (count === 0) return;
      const gather = document.createElement("button");
      gather.className = "thread-replies";
      gather.setAttribute("type", "button");
      gather.setAttribute("title", "Gather this message's replies under it");
      gather.setAttribute("aria-pressed", "false");
      gather.style.setProperty("--thread-hue", deps.threadHue(id));
      gather.textContent = deps.threadCount(count, exact);
      gather.addEventListener("click", deps.inThisColumn(() => deps.guardQuietly(() => deps.toggleGathered(String(message.id), row))()));
      replyRowOf(row, ["thread-replies", "thread-unread", "thread-unread-preview"]).append(gather);
      (row as { threadRepliesChip?: HTMLElement | null }).threadRepliesChip = gather;
    }
  }

  function gatherCount(id: string, message: Message, held: number = 0): { count: number | null; exact: boolean } {
    const own = (message as { thread?: { reply_count?: number; reply_count_exact?: boolean } }).thread as { reply_count?: number; reply_count_exact?: boolean };
    const counted = typeof own.reply_count === "number" && own.reply_count > 0
      ? { count: own.reply_count, exact: own.reply_count_exact as boolean }
      : deps.threadReplies(id, message);
    const count = counted.count;
    const exact = counted.exact;
    return typeof count === "number" ? { count: Math.max(count as number, held), exact } : { count: held || null, exact: true };
  }

  function refreshOpenPicker(): void {
    if (pickerPopup && !pickerPopup.hidden) drawThreadPickerPopup(el("thread-select") as HTMLSelectElement);
  }

  return {
    noteThreadListLanded, threadWords, threadName, threadChoices, openThreadChoice,
    knownThreadChoice, openThreadName, olderThreadsOnServer, renderThreadSelect, refreshOpenPicker,
    renderThreadHeading, onThreadSelect, refreshThreadDirectory, openThread, closeThread,
    olderThreadsToRead, loadOlderThreads, takeThreadsEvent, takeOlderEvent, olderThreadsFailure, threadCards, addThreadDecoration, gatherCount,
    threadPagesLoading: () => threadPages.channel === String(deps.selectedChannelId()) && (threadPages.loading || olderThreadsPending()),
    noteNewestThreadPage,
    forgetDirectoryRead: (channel: string) => { threadDirectoryReadAt.delete(channel); },
    directoryReadAt: threadDirectoryReadAt,
    threadListFailure: (channel: string) => threadListFailures.get(channel) || "",
    threadListNotice: () => listNotices.get(String(deps.selectedChannelId())) || "",
    threadListLandedAt: (channel: string) => threadListLandedAt.get(channel),
    forgetReadState,
  };
}
