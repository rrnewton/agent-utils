// Searching what is on screen, and the lines between rows (`#624 voice-page-modularity`, moved
// from the legacy script into view/channel): the search language on the page, hiding every row
// that does not match, the counts and empty sentences, the hits drawn where they are, and one
// pass drawing every seam — unmatched gaps and days. Why each behaves as it does is told where
// the legacy script held them. The field itself, the server's search, and the read runs stay
// their owners'; this asks for them.

import type { ScrollCause } from "./scrollkeep.ts";
import type { Message } from "../../contract/index.ts";
import { linksIn, mergeLinks, searchTermMatches } from "../../foundation/index.ts";
import { searchScopeWords } from "../../present/notices/index.ts";
import { LINK_KINDS, seamPlan } from "../../present/rows/index.ts";
import { dayClock, dayKeyOf, messageTimeLabel } from "../../present/time/index.ts";
import { classWords, setClassWord, setTextIfChanged } from "../dom/index.ts";
import { anchorsAmong, findableParts, textHits, textRunsOf } from "./hits.ts";
import { idsOf, isMessageRow, rowMessages, rowSentMs, rowShown } from "./rows.ts";
import { createSeamLines } from "./seams.ts";
import { renderedText } from "./text.ts";
import { rowTime } from "./time.ts";
import type { SeamLines } from "./seams.ts";

/** The lists a filter may touch, in document order. */
export const SEARCH_LISTS = ["transcript", "thread-list", "discord-log", "pinned-log", "outgoing-log"];

const MAIN_REPLIES_SEARCHED = "Main shows a thread when a reply held here matches; All may hold more replies.";
const SEARCH_EMPTY_LOADED = "Nothing in the messages loaded so far matches that search.";
const SEARCH_HIT_CLASS = "search-hit";
const SEARCH_HIT_LINK_CLASS = "search-hit-link";
const EXCERPT_SURELY_SHOWN = 60;
const EXCERPT_CONTEXT = 30;
const EXCERPT_PLACES = 3;

/** The search field, as far as the filter reads it (core/search owns it; the page instantiates it). */
export interface SearchFieldLike {
  open(): boolean;
  query(): string;
  marked(): string;
  links(): boolean;
  linksUrlsOnly?(): boolean;
  linksIncludeText?(): boolean;
  markSoon(): void;
  markNow(): void;
}

/** A row carrying what the search put on it. */
type SearchRow = HTMLElement & {
  searchMarks?: {
    key: string; links: Node | null; marks: HTMLElement[]; outlined: Element[];
    author: Element | null; excerpt: HTMLElement | null;
  } | null;
  linkView?: { node?: Node } | null;
  foldEntry?: { body: HTMLElement } | null;
  linkText?: string;
  /** `#1913`: the row's findable text, folded once when the row is drawn (`searchFold`), so the
   * typing-fast pass matches with substring checks and never re-folds or re-reads a message. */
  foldedSearch?: string;
  /** `#1984 vibe-talk-search-typing-changed-only`: the `search-hidden` word as this owner last
   * left it, so a pass writes the class only on rows whose visibility actually changed. */
  searchHidden?: boolean;
  runDays?: string;
  seamLine?: unknown;
};

/** One column's count from its last pass of the search. */
export interface SearchCount {
  matched: number;
  loaded: number;
  /** `#2200 vibe-talk-search-tab-counts-match-cards`: the loaded half of the one
   * search-result fold — matched loaded messages per disjoint bucket
   * (Main = top-level, Threads = replies only, Transcripts = classed). */
  buckets: { main: number; threads: number; transcripts: number };
  tally: {
    linked: number; kept: number; saidLinked: number;
    everywhere: Map<string, number>; matching: Map<string, number>;
  };
  pinned: boolean;
}

/** The shared search language, as far as the filter uses it (core/search owns it). */
export interface SearchLanguage {
  parsedQueries: { parsed(query: string): { node: unknown; terms: string[] } };
  openedGaps: { ids(key: string, view: string, create: boolean): Set<string> | null; cards(key: string, create: boolean): { threads: Set<string>; ids: Set<string> } | null };
  searchSubject(parts: unknown): unknown;
  searchQueryMatches(node: unknown, subject: unknown, dayStart: unknown): boolean;
  searchQueryTree(node: unknown): unknown;
  searchFold(text: unknown): string;
}

/** What searching the rows asks of the page. */
export interface SearchRowsDependencies {
  readonly searchField: SearchFieldLike;
  readonly language: SearchLanguage;
  /** `#1825`: expand a parsed query's `label:` slugs through the label groups. */
  expandLabelQuery(node: unknown): unknown;
  byId(id: string): HTMLElement;
  leftById(id: string): HTMLElement;
  view(): string;
  screen(): string;
  side(): boolean;
  sideShowing(): boolean;
  sideColumnUp(): boolean;
  inColumn<T>(column: unknown, fn: () => T): T;
  inThisColumn<A extends unknown[]>(fn: (...args: A) => void): (...args: A) => void;
  mainColumn(): unknown;
  sideColumnRecord(): { searched: SearchCount | null };
  mainColumnRecord(): { searched: SearchCount | null };
  setSearched(count: SearchCount): void;
  searchWalkHeld(): boolean;
  preservingScroll(fn: () => void, cause?: ScrollCause): void;
  /** `#2552`: hold `anchor` at its present top across `fn`, through the scroll owner.
   * Optional for doubles, which fall back to `preservingScroll`. */
  preservingScrollAt?(anchor: Element, fn: () => void): void;
  /** `#2257`: move the list by `delta` through the scroll owner (its own write). Optional for doubles. */
  nudge?(area: HTMLElement, delta: number): void;
  /** `#2257`: the viewport y the floating search panel covers down to (the filter keeper's head). */
  floatingClearance?(area: Element): number;
  /**
   * `#2424`: hold `row`'s top through the scroll owner with the room the list lacks where it cannot
   * scroll that far (`holdRowAt`, as a filter change holds its row). Optional for doubles.
   */
  holdRowAt?(area: HTMLElement, row: HTMLElement, delta: number): void;
  /**
   * `#2424`: tell the filter's place-keeper the fast pass kept `kept` where `read` (the row being read
   * as the key came, at `readTop`) stood, so the settled pass keeps it too rather than measuring a
   * fresh anchor (the newest line, where the list's foot came up to the reader). Optional for doubles.
   */
  holdFastPassRow?(kept: HTMLElement, read: HTMLElement, readTop: number): void;
  /** `#2200`: bring a row into view through the scroll owner (`#1251`), so an
   * opened run's first row lands fully below the chip panel. Optional for doubles. */
  intoView?(element: Element, block: string): void;
  applyReadRuns(): void;
  threading(): boolean;
  heldMessages(): Message[];
  currentChannel(): string;
  selectedChannelId(): string;
  threadOf(message: unknown): string | null;
  messageText(message: Message): string;
  messageLinks(message: Message): Array<{ href: unknown; name?: unknown }>;
  rawTextOf(message: Message): string;
  selectionView(): string;
  authorChoosing(): string;
  authorPasses(row: Element, author: string, mine?: boolean): boolean;
  /** `#3506 mobile-search-unread-only`: whether a message row is read, by the one rule the
   * read modes share (`rowIsRead` over `stillToDo`, unread replies included). Optional for doubles,
   * which then judge no row read. */
  rowIsRead?(row: Element): boolean;
  authorEmptySentence(author: string, typed: boolean, pinned: boolean): string;
  gatheredParent(): unknown;
  putRepliesBack(): void;
  pinsOnly(): boolean;
  /** `#1853`: whether a message id is in the channel's pin set, read fresh at
   * match time (pinning never replaces the message object, so the cached
   * subject cannot carry it). Optional for test doubles. */
  isPinnedId?(id: unknown): boolean;
  showRowLinks(row: Element): number;
  /** `#2507`: the count `showRowLinks` would answer, drawing nothing. Optional for doubles. */
  shownLinkCount?(row: Element): number;
  /** `#2507`: whether the owner wrote a far card's message, as the dress would read it (cards are never
   * dressed, `#2422`). Optional for doubles. */
  cardIsMine?(row: Element): boolean;
  takeDownRowLinks(row: Element): number;
  heldLinks(row: Element): Array<{ kind: string }>;
  linksOf?(row: Element): Array<{ kind: string }>;
  hiddenKindNames(tally: Map<string, number>): string;
  renderLinkKindCounts(counts: Map<string, number>): void;
  drawCardGaps(list: HTMLElement): void;
  openedCardGaps(create: boolean): { threads: Set<string> } | null;
  openUnpackGap(row: Element, below: boolean): HTMLElement | null;
  openCardGap(row: Element, below: boolean): HTMLElement | null;
  renderReplyLinks(): void;
  renderOlderControl(): void;
  scheduleServerSearch(): void;
  captureCredential?(): () => boolean;
  /** `#1913`: retire bucket chips earned by an older query (O(1), no fetch). Optional for doubles. */
  /** `#2256`: `loadedHits` is how many loaded rows the fast pass stood for the words. */
  retireStaleBuckets?(loadedHits?: number): void;
  /** `#2200`: whether a bucket's results stand in the timeline, or null where the
   * bucket fold is not standing for this search (no server search in play). */
  bucketOn?(id: string): boolean | null;
  /** `#2200`: the one search-result fold's counts per bucket chip, or null where
   * the fold is not standing. `total` is their sum. */
  foldCounts?(): {
    counts: Map<string, number>; total: number;
    loadedSelected: number; freshSelected: number; outsideSelected?: number;
  } | null;
  /** `#3506`: a change to the room at the lists' head, both scrollers held. Optional for doubles. */
  holdingHeadChange?(mutate: () => void): void;
  /** `#2251`: whether the Transcripts screen is up (its scope words are its own). Optional for doubles. */
  transcriptsOpen?(): boolean;
  /** `#2283`: a pass just dressed the rows (search-hidden among them) — the lit cards
   * re-mark which lists hold a standing highlighted card. Optional for doubles. */
  afterSearchPass?(): void;
  placeInlineReply(): void;
  placeRowsInPlaceAgain(): void;
  replyDocked(): boolean;
  changeChannelView(view: string): unknown;
  channelViewWords(): string;
  historyReach(): { whole: boolean; start: boolean; topLevel: boolean; saved: boolean; proven: boolean; dense: number; from: number | null; threads: number; full: number };
  historyReadToStart(): boolean;
  messagesWords(count: number): string;
  searchMomentWords(at: number): string;
  reachBackWords(from: number | null): string;
  reachClause(reach: unknown): string;
  oldestLoadedMs(): number | null;
  holdsWholeHistory(): boolean;
  /** `#2269`: whether the server's search answered these words over the channel's whole history. Optional for doubles. */
  serverAnsweredWholeHistory?(): boolean;
  hidingRead(): boolean;
  threadListOnScreen(): boolean;
  cardCount(): { cards: number; shown: number };
  pinProblem(): string;
  pinRevision(): unknown;
  pinChannel(): string | null;
  currentChannelId(): string | null;
  isFolded(entry: { li: Element }): boolean;
  readRunsSuspended(): boolean;
  searchKey(): string;
  viewKey(): string;
  runDaysOf(row: SearchRow): string;
  placeInReadRun(row: SearchRow, role: string, count: number): void;
  readRunCount(row: SearchRow): number;
  changing(): boolean;
  currentFilterHold(): { row: unknown } | null;
  keepFilterHold(): void;
  visibleList(): Element | null;
}

/** The search's commands and questions. */
export interface SearchRows {
  markSearchSoon(): void;
  markSearchNow(): void;
  searchParsed(query: string): { node: unknown; terms: string[] };
  searchTyped(query: string): boolean;
  searchIdentity(query: string): string;
  searchable(row: Element, ...parts: unknown[]): void;
  applySearch(): void;
  /** `#1913`: the typing-fast pass — row visibility from cached folded text only. */
  applySearchFast(): void;
  searchInAll(): unknown;
  renderSearchInAll(): void;
  renderSearchCount(typed: boolean, links: boolean, author?: boolean, unread?: boolean): void;
  refreshSearchCount(): void;
  listEmptied(): boolean;
  drawSeams(list: HTMLElement): void;
  seamsAfterMidnight(): void;
  openSearchGap(row: Element, below: boolean): HTMLElement | null;
  inOpenedGap(row: Element, opened: Set<string> | null): boolean;
  rowsChosen(): boolean;
  rowDay(row: Element): number | null;
  markSearchHits(row: Element, terms: string[]): void;
  messageMatches(node: unknown, message: unknown): boolean;
  sayCardCount(): void;
  readonly openedGaps: SearchLanguage["openedGaps"];
  placeSeam(row: Element, seam: unknown, below: boolean): void;
  seamDrawn(row: Element, seam: unknown, below: boolean): boolean;
  threadsWithHits(node: unknown): Set<string>;
  rowMatches(row: Element, node: unknown, text: string | null): boolean;
  /** `#1825`, on the search bar since `#1852`: "Whole threads" — a thread with any hit shows whole. Off by default. */
  setEntireThreads(on: boolean): void;
  entireThreads(): boolean;
  /** `#3506 mobile-search-unread-only`: Unread only — the bar keeps only rows and cards
   * that aren't read. Off by default, and it goes with the bar as the other filters do. */
  setUnreadOnly(on: boolean): void;
  unreadOnly(): boolean;
  /** `#1895 vibe-talk-link-search-semantics`: the query's folded terms while Links is on, else null. */
  linkTerms(): string[] | null;
  /** `#1895`: threads holding a held message whose link address or name holds every term. */
  threadsWithLinkHits(terms: readonly string[]): Set<string>;
  /** `#1895`: threads holding any link at all, for Links with no query. */
  threadsWithLinks(): Set<string>;
  /** `#1895`: whether a row's own links hold every term, in address or name. */
  rowLinkMatch(row: Element, terms: readonly string[]): boolean;
  /** `#1895`: whether a row holds any link at all. */
  rowHasLink(row: Element): boolean;
  /** `#2251`: say on the field what it searches — the view it is opened over. */
  renderSearchScope(): void;
  /**
   * `#2507`: the page's own filters beyond the words (Links, the author filter) as a far card of the
   * server's search must pass them — the rule a loaded row passes in `applySearch` — or null while none
   * is in force.
   */
  placedCardFilter(): ((row: Element) => boolean) | null;
}

/** No search open, no seams drawn. */
export function createSearchRows(deps: SearchRowsDependencies): SearchRows {
  const el = deps.byId;
  const leftEl = deps.leftById;
  const searchField = deps.searchField;

  function markSearchSoon(): void {
    searchField.markSoon();
  }

  function markSearchNow(): void {
    searchField.markNow();
  }

  /** `#1984`: put `search-hidden` on `row` only where its visibility changed. The per-row bit is
   * reconciled with the class the row actually wears, so a row another writer (the side cards)
   * changed is never left stale: a matching class costs no DOM write, a differing one is written
   * once and the bit follows it. */
  function setSearchHidden(row: SearchRow, hidden: boolean): void {
    const wears = classWords(row).includes("search-hidden");
    if (row.searchHidden === hidden && wears === hidden) return;
    if (wears !== hidden) setClassWord(row as never, "search-hidden", hidden);
    row.searchHidden = hidden;
  }

  const parsedQueries = deps.language.parsedQueries;

  function searchParsed(query: string): { node: unknown; terms: string[] } {
    return parsedQueries.parsed(query);
  }

  const searchTyped = (query: string): boolean => searchParsed(query).node !== null;
  const searchIdentity = (query: string): string => JSON.stringify(deps.language.searchQueryTree(searchParsed(query).node));
  const searchDayStart = (day: { year: number; month: number; day: number }): number =>
    new Date(day.year, day.month - 1, day.day).getTime();

  const subjectByMessage = new WeakMap<object, unknown>();

  // `#1895 vibe-talk-link-search-semantics`. Every link a message holds, for
  // matching: the drawn anchors and the addresses read from its text as
  // written, joined by address, the fuller name kept. The drawn anchors alone
  // lose a name the writing holds (a Slack `<url|label>` nested in a markdown
  // `[label](url)`, whose drawn words may be shortened), and the text alone
  // loses what only the rendering drew; together they are the links the
  // reader could follow.
  const matchLinksByMessage = new WeakMap<object, Array<{ href: string; name: string }>>();

  function messageMatchLinks(message: Message): Array<{ href: string; name: string }> {
    let held = matchLinksByMessage.get(message);
    if (!held) {
      held = mergeLinks(deps.messageLinks(message), linksIn(deps.rawTextOf(message)));
      matchLinksByMessage.set(message, held);
    }
    return held;
  }

  const linksOn = (): boolean => searchField.open() && searchField.links();
  const urlsOnly = (): boolean => linksOn() && Boolean(searchField.linksUrlsOnly?.());
  const includeLinkText = (): boolean => Boolean(searchField.linksIncludeText?.());

  const linkTextByMessage = new WeakMap<object, Map<string, string>>();

  /** Links as one folded text: addresses alone, or addresses and display names. */
  function foldedLinks(links: ReadonlyArray<{ href: string; name: string }>, withText: boolean): string {
    return deps.language.searchFold(links.map((link) => withText ? `${link.href}\n${link.name}` : link.href).join("\n"));
  }

  function messageLinkText(message: Message, withText = true): string {
    let texts = linkTextByMessage.get(message);
    if (!texts) { texts = new Map(); linkTextByMessage.set(message, texts); }
    const key = withText ? "text" : "urls";
    let text = texts.get(key);
    if (text === undefined) {
      text = foldedLinks(messageMatchLinks(message), withText);
      texts.set(key, text);
    }
    return text;
  }

  /** Whether every term is in a message's links, in the standing mode (`#1895`, `#211`). */
  const messageLinkMatch = (message: Message, terms: readonly string[]): boolean =>
    terms.length > 0 && terms.every((term) => searchTermMatches(messageLinkText(message, !urlsOnly() || includeLinkText()), term));

  function messageSubject(message: Message): unknown {
    let subject = subjectByMessage.get(message);
    if (!subject) {
      subject = deps.language.searchSubject({
        author: String(message.author || ""),
        authorId: String((message as { author_id?: unknown }).author_id || ""),
        text: deps.messageText(message),
        // `#1895`: a link's name is searchable text beside its address, so a
        // word held only in a label is found, with Links on or off.
        links: messageMatchLinks(message).flatMap((link) => [link.href, link.name]),
        createdMs: Date.parse(String((message as { timestamp?: unknown }).timestamp)) || 0,
        inThread: Boolean((message as { thread?: { is_root?: boolean } }).thread && (message as { thread?: { is_root?: boolean } }).thread?.is_root === false),
        // `#1825`: the labels the server derived and served with the message.
        labels: ((message as { labels?: unknown }).labels as string[] | undefined) || [],
        // `#2279`: the plain labels added from the message menu, served beside them.
        plainLabels: ((message as { plain_labels?: unknown }).plain_labels as string[] | undefined) || [],
      } as never);
      subjectByMessage.set(message, subject);
    }
    return subject;
  }

  const messageMatches = (node: unknown, message: unknown): boolean => {
    const one = message as Message;
    // `#211 link-filter`: under Links the query and the hyperlink must be in the SAME
    // message, so dates, labels, authors and operators compose with the link instead of
    // a link-term rescue bypassing them. URLs only narrows word/phrase leaves to the
    // addresses (and the display names, when included); every other leaf reads the
    // message as it always did, because the same tree runs over a cloned subject.
    if (linksOn() && messageMatchLinks(one).length === 0) return false;
    // `#1853`: `pinned` is read fresh (see `isPinnedId`), never from the cache.
    const base = messageSubject(one) as { pinned?: boolean; text: string };
    const subject = {
      ...base,
      ...(urlsOnly() ? { text: messageLinkText(one, includeLinkText()) } : {}),
      pinned: deps.isPinnedId ? deps.isPinnedId(one.id) : false,
    };
    return deps.language.searchQueryMatches(node, subject as never, searchDayStart as never);
  };

  function rowMatches(row: Element, node: unknown, text: string | null): boolean {
    const messages = rowMessages(row);
    if (messages.length > 0) return messages.some((message) => messageMatches(node, message));
    if (text === null) return false;
    if (!linksOn()) return deps.language.searchQueryMatches(node, deps.language.searchSubject({ text }), searchDayStart as never);
    const written = (row as SearchRow).linkText;
    const links = typeof written === "string" ? linksIn(written) : [];
    if (links.length === 0) return false;
    const subject = urlsOnly()
      ? { ...(deps.language.searchSubject({ links: links.map((link) => link.href) }) as object), text: foldedLinks(links, includeLinkText()) }
      : deps.language.searchSubject({ text, links: links.flatMap((link) => [link.href, link.name]) });
    return deps.language.searchQueryMatches(node, subject as never, searchDayStart as never);
  }

  function threadsWithHits(node: unknown): Set<string> {
    const hits = new Set<string>();
    if (!node || !deps.threading() || deps.currentChannel() !== String(deps.selectedChannelId())) return hits;
    for (const message of deps.heldMessages()) {
      const id = deps.threadOf(message);
      const thread = (message as { thread?: { is_root?: boolean } }).thread;
      if (id && thread && thread.is_root === false && messageMatches(node, message)) hits.add(String(id));
    }
    return hits;
  }

  // `#1895 vibe-talk-link-search-semantics`. Under Links the query is read
  // against the links themselves: a thread holds a hit when any held message
  // of it — its root or a reply — has a link whose address or name holds the
  // terms, and with no query every thread holding a link at all is listed.
  function threadsWithLinkHits(terms: readonly string[]): Set<string> {
    const hits = new Set<string>();
    if (terms.length === 0 || !deps.threading() || deps.currentChannel() !== String(deps.selectedChannelId())) return hits;
    for (const message of deps.heldMessages()) {
      const id = deps.threadOf(message);
      if (id && messageLinkMatch(message, terms)) hits.add(String(id));
    }
    return hits;
  }

  function threadsWithLinks(): Set<string> {
    const hits = new Set<string>();
    if (!deps.threading() || deps.currentChannel() !== String(deps.selectedChannelId())) return hits;
    for (const message of deps.heldMessages()) {
      const id = deps.threadOf(message);
      if (id && messageMatchLinks(message).length > 0) hits.add(String(id));
    }
    return hits;
  }

  function linkTerms(): string[] | null {
    if (!searchField.open() || !searchField.links()) return null;
    return searchParsed(searchField.query()).terms;
  }

  function rowLinkMatch(row: Element, terms: readonly string[]): boolean {
    if (terms.length === 0) return false;
    const messages = rowMessages(row);
    if (messages.length > 0) return messages.some((message) => messageLinkMatch(message, terms));
    const text = (row as SearchRow).linkText;
    if (typeof text !== "string") return false;
    const folded = foldedLinks(linksIn(text), !urlsOnly() || includeLinkText());
    return terms.every((term) => searchTermMatches(folded, term));
  }

  function rowHasLink(row: Element): boolean {
    const messages = rowMessages(row);
    if (messages.length > 0) return messages.some((message) => messageMatchLinks(message).length > 0);
    const text = (row as SearchRow).linkText;
    return typeof text === "string" && linksIn(text).length > 0;
  }

  // `#1825` "Whole threads" (the search-bar toggle since `#1852`): off,
  // individual hits as always; on, every held message of a thread with a hit
  // stands. It ANDs with the #1797 buckets: buckets choose which scopes
  // contribute hits, this chooses whether a hit brings its thread with it.
  // The one parsed query drives it, so a plain word and a `label:` search
  // (group-expanded in `applySearch`) behave the same.
  let entireThreadsOn = false;
  // `#3506 mobile-search-unread-only` (owner UI P0 179): Unread
  // only, on the search bar. The cards' old Unread only (`#259`) went with
  // the read mode (`#432`), and Hide read went after it (`#1168`), so a
  // phone search for a busy word brought back everything already dealt
  // with. This is a filter of the bar's own, not a read mode back again:
  // it stands only while the bar is open, it ANDs with the words and every
  // other filter here, and closing the bar takes it away with the rest.
  let unreadOnlyOn = false;

  /**
   * Whether `row` of list `id` is still unread, by the page's one rule. A
   * thread card answers for its thread (`data-thread-read`, which
   * `threadIsRead` draws), a message row for its messages
   * (`deps.rowIsRead`, so a Main root with unread replies isn't read). A
   * row that stands for no message — a call turn, a notice, a send still
   * on its way, and a waiting card, which holds no messages of its own —
   * has no read state to fail: `rowIsRead` already answers that it isn't
   * read, so this doesn't walk the row's messages a second time to learn
   * the same thing. Shown infrastructure is the one exception (`#3469`):
   * it isn't read either, but not-read isn't unread any more, so a system
   * row or card doesn't stand or count here — the far hits already answer
   * that way through `stillToDo`, and the two halves of one search have to
   * agree. Asking `rowIsUnread` instead would lose the rows that stand for
   * no message, which this keeps on purpose. The call's own list isn't the
   * channel's, so the toggle (which only stands over the channel) never empties a transcript it was
   * left on over.
   *
   * A keystroke pays this only for a row the words already matched
   * (`passesPageFilters` asks it last), and it reads no layout and no text:
   * a card's own attribute, or the row's messages against the dismissal set
   * with two flag checks each. The typing-fast walk holds it to that over
   * 800 rows, where every routine row matches.
   */
  function rowUnread(row: Element, id: string): boolean {
    if (id === "transcript") return true;
    if (row.getAttribute("data-system") === "true") return false;
    if (row.hasAttribute("data-thread-read")) return false;
    return !deps.rowIsRead || !deps.rowIsRead(row);
  }
  // `#2258`: the search key + row the thread-view parking already parked
  // this search; a later pass (the server ask, the answer) never parks it
  // again, because an intervening redraw's scroll restore undoes the
  // parking and the re-park paints a one-frame move of the reader's row.
  let parkedFor = "";

  /** Every thread (by `threadOf`) holding a held message that matches. */
  function entireThreadHits(node: unknown): Set<string> {
    const hits = new Set<string>();
    if (!node || !deps.threading()) return hits;
    for (const message of deps.heldMessages()) {
      const id = deps.threadOf(message);
      if (id && messageMatches(node, message)) hits.add(String(id));
    }
    return hits;
  }

  const rowInHitThread = (row: Element, hits: Set<string>): boolean => rowMessages(row).some((message) => {
    const id = deps.threadOf(message);
    return Boolean(id) && hits.has(String(id));
  });

  const rowHeadsHitThread = (row: Element, hits: Set<string>): boolean => rowMessages(row).some((message) => {
    const id = deps.threadOf(message);
    const thread = (message as { thread?: { is_root?: boolean } }).thread;
    return Boolean(id) && Boolean(thread) && (thread as { is_root?: boolean }).is_root === true && hits.has(String(id));
  });

  function searchable(row: Element, ...parts: unknown[]): void {
    const text = parts.filter(Boolean).join(" ");
    row.setAttribute("data-search", text.toLowerCase());
    // `#1913`: folded once here, at draw time, so a keystroke never pays to fold it again.
    (row as SearchRow).foldedSearch = deps.language.searchFold(text);
  }

  /** Whether `tree` (the corpus notation of a parsed query) is only plain words/phrases joined
   * by AND — the shape the typing-fast pass can answer exactly from cached folded text. Any other
   * shape (OR, negation, field operators) passes through fast and is settled by the full pass. */
  function plainAndOnly(tree: unknown): boolean {
    if (!Array.isArray(tree) || tree.length === 0) return false;
    const kind = tree[0];
    if (kind === "word" || kind === "phrase") return true;
    if (kind === "and") return tree.slice(1).every((child) => plainAndOnly(child));
    return false;
  }

  /**
   * `#2257 vibe-talk-search-fast-pass-holds-reader` (owner 370): the row being read as the fast
   * pass starts: the first drawn row of the list on screen reaching below the floating search panel,
   * found by a binary search over the rows that stand (the search-hidden ones are skipped by their
   * class, never measured), so a capture costs O(log n) layout reads however long the channel is.
   * Null at the very top of the list (nothing above to hide), off the main screen, or where nothing
   * lays out.
   */
  function fastPassAnchor(): { row: Element; top: number; area: HTMLElement } | null {
    if (deps.side() || deps.screen() !== "main" || deps.view() !== "discord" || !deps.nudge) return null;
    const area = el("scroll-area") as HTMLElement;
    const list = deps.visibleList();
    if (!list || !(area.scrollTop > 0) || typeof area.getBoundingClientRect !== "function") return null;
    // The same head the filter's place-keeper measures from (`filterAnchor`): the first row reaching
    // below the floating search panel, so the settled pass keeps the row this pass kept.
    const edge = deps.floatingClearance ? deps.floatingClearance(area) : area.getBoundingClientRect().top;
    const standing: Element[] = [];
    for (const row of list.children) {
      if ((row as HTMLElement).hidden || row.getAttribute("data-read-run") === "member") continue;
      if (classWords(row as SearchRow).includes("search-hidden")) continue;
      standing.push(row);
    }
    let lo = 0;
    let hi = standing.length;
    while (lo < hi) {
      const mid = (lo + hi) >> 1;
      if ((standing[mid] as HTMLElement).getBoundingClientRect().bottom > edge) hi = mid;
      else lo = mid + 1;
    }
    const row = standing[lo];
    return row ? { row, top: row.getBoundingClientRect().top, area } : null;
  }

  /**
   * `#2257`: put the row being read back at its top after the fast pass's visibility writes. Still
   * standing, it keeps its top (dy 0). Hidden by the new words, the nearest standing row at or below
   * it takes its place, or above it where none stands below. One or two layout reads.
   */
  function keepFastPassAnchor(hold: { row: Element; top: number; area: HTMLElement }): void {
    const stands = (row: Element | null): boolean => Boolean(row) && !(row as HTMLElement).hidden &&
      (row as Element).getAttribute("data-read-run") !== "member" && !classWords(row as SearchRow).includes("search-hidden");
    let kept: Element | null = stands(hold.row) ? hold.row : null;
    for (let next = hold.row.nextElementSibling; !kept && next; next = next.nextElementSibling) if (stands(next)) kept = next;
    for (let prev = hold.row.previousElementSibling; !kept && prev; prev = prev.previousElementSibling) if (stands(prev)) kept = prev;
    if (!kept || !deps.nudge) return;
    const delta = kept.getBoundingClientRect().top - hold.top;
    // `#2424` (owner 2026-11-27, rule 370): where the list the new words left cannot scroll that far
    // (its foot came up past the place, or it starts below it), the row is held with the room the list
    // lacks, not nudged into the browser's clamp, which moved it a frame later as the foot settled; and
    // the settled pass is told the row this pass kept, so it keeps it instead of following the foot the
    // clamp would have left the reader at.
    const area = hold.area;
    const wanted = area.scrollTop + delta;
    if (deps.holdRowAt && (wanted < -0.5 || wanted > area.scrollHeight - (area.clientHeight || 0) + 0.5)) {
      deps.holdRowAt(area, kept as HTMLElement, delta);
    } else {
      deps.nudge(area, delta);
    }
    // The row the settled pass keeps is the one the reader now reads: the first standing below the
    // floating panel once this pass placed its row (the kept row itself, or the next one where the
    // kept row is short and stands under the panel, as a hidden row's stand-in can).
    if (deps.holdFastPassRow) {
      const reading = fastPassAnchor();
      deps.holdFastPassRow((reading ? reading.row : kept) as HTMLElement, hold.row as HTMLElement, hold.top);
    }
  }

  /**
   * `#1913 vibe-talk-search-typing-lag`: the pass that runs inside the input event. It only
   * toggles each row's `search-hidden` word from the row's cached folded text (substring checks,
   * no message re-read, no link/thread scan, no seam draw, no layout read). Everything slower —
   * the count and empty sentence, thread and link lookups, tallies and link-kind counts, seams,
   * hit marks, the server ask and the place-keeping hold — is the full `applySearch`, which the
   * field's typing schedules once the typing pauses, in the same words it uses today. A query
   * the fast pass cannot answer exactly (operators, Links, an author or Pinned narrowing, Whole
   * threads) is shown through here and settled exactly by that full pass moments later.
   */
  function applySearchFast(): void {
    // `#2257`: the row being read is taken just before the first visibility write, never on a pass
    // that writes nothing (no layout read at all then), and always while the layout is still the
    // one the reader saw.
    let hold: { row: Element; top: number; area: HTMLElement } | null = null;
    let taken = false;
    const hide = (row: SearchRow, hidden: boolean): void => {
      if (!taken && (row.searchHidden !== hidden || classWords(row).includes("search-hidden") !== hidden)) {
        taken = true;
        hold = fastPassAnchor();
      }
      setSearchHidden(row, hidden);
    };
    const node = searchField.open() ? searchParsed(searchField.query()).node : null;
    const typed = node !== null;
    const links = searchField.open() && searchField.links();
    const author = deps.authorChoosing();
    const terms = typed ? searchParsed(searchField.query()).terms : [];
    const exact = typed && !links && author === "everyone" && !deps.pinsOnly() && !entireThreadsOn &&
      plainAndOnly(deps.language.searchQueryTree(node));
    let standing = 0;
    for (const id of SEARCH_LISTS) {
      if (deps.side() && id === "transcript") continue;
      const list = el(id);
      for (const row of list.children) {
        // `#2200`: server-placed rows follow their bucket even on the fast
        // pass, so an edited query never leaves a toggled-off bucket's rows
        // standing while the full pass is still to come.
        // `#2551 search-fill-unfiltered`: an island's gap seam is no message, never judged: it stands while the search does.
        if (row.hasAttribute("data-island-gap")) continue;
        // `#2426` R4: a far result's seam (`data-hit-seam`) stands with its card's bucket, as the card does.
        if (row.hasAttribute("data-server-hit") || row.hasAttribute("data-hit-seam")) {
          const bucket = row.getAttribute("data-bucket");
          const on = !deps.bucketOn || bucket === null ? null : deps.bucketOn(bucket);
          if (on === false) hide(row as SearchRow, true);
          continue;
        }
        const text = row.getAttribute("data-search");
        if (text === null) continue;
        let hit = true;
        if (typed && exact) {
          const folded = (row as SearchRow).foldedSearch ?? text;
          hit = terms.every((term) => searchTermMatches(folded, term));
        }
        // `#3506`: read state is already on the row, so Unread only costs
        // this pass no read of a message's words and no layout: a read row
        // a keystroke would otherwise show through stays away, and the
        // settled pass only has the words left to settle.
        if (hit && unreadOnlyOn && searchField.open() && !rowUnread(row, id)) hit = false;
        hide(row as SearchRow, !hit);
        if (hit) standing += 1;
      }
    }
    // `#2257`: the row being read keeps its top across the visibility writes above it.
    const held = hold as { row: Element; top: number; area: HTMLElement } | null;
    if (held) keepFastPassAnchor(held);
    // `#1913`: retire the previous query's bucket chips at once (O(1)); the server ask and
    // its counts stay debounced with the full pass — no fetch, no recompute leaves this event.
    // `#2256`: the rows it stood decide the chip panel's head room in this same event.
    if (!deps.side() && deps.retireStaleBuckets) deps.retireStaleBuckets(standing);
    deps.afterSearchPass?.();
  }

  /** `#2200`: the one disjoint bucket a message counts in: Transcripts when its
   * thread is classed, Threads for a reply only, Main for everything else
   * (top-level and thread roots). The same rule `hitBucket` partitions the
   * server's fresh hits by, so a message is never in two buckets. */
  function messageBucket(message: Message): "main" | "threads" | "transcripts" {
    const thread = (message as { thread?: { is_root?: boolean; class?: unknown } }).thread;
    if (thread && thread.class) return "transcripts";
    if (thread && thread.is_root === false) return "threads";
    return "main";
  }

  /** `#2200`: whether `row`'s bucket stands in the timeline under the fold:
   * true where the fold is not standing (older behaviour), else the bucket's
   * own toggle. A row's bucket is its own messages' bucket: a thread root
   * standing for its matching replies is a Main card, as it always was —
   * the replies themselves are the Threads hits, and they have no row in
   * Main. (`viaThread` is kept for the tally's sake, not the gate's.) */
  function bucketPasses(row: Element, viaThread: boolean): boolean {
    void viaThread;
    if (!deps.bucketOn) return true;
    const probe = deps.bucketOn("main");
    if (probe === null) return true;
    const messages = rowMessages(row);
    let bucket: string = "main";
    if (!viaThread && messages.length > 0) {
      const buckets = new Set(messages.map((message) => messageBucket(message)));
      bucket = buckets.size === 1 ? [...buckets][0]! : buckets.has("threads") && !buckets.has("main") ? "threads" : "main";
    }
    // In a thread view every loaded row is this thread's, whatever its shape.
    if (bucket !== "transcripts" && deps.selectionView() === "thread") bucket = "thread";
    return deps.bucketOn(bucket) === true;
  }

  function searchScope(): string[] {
    return SEARCH_LISTS.filter(
      (id) => !el(id).hidden && (id === "transcript") === (deps.view() === "voice")
    );
  }

  /** The last settled pass's input fingerprint, live only for its task. */
  let settledStamp: { key: string; live: boolean } | null = null;

  /** The page's own filters beyond the words, as one pass reads them (`passesPageFilters`). */
  interface PageFilters {
    links: boolean;
    author: string;
    linkThreads: Set<string> | null;
    /** `#3506`: Unread only, for a loaded row. A far card's read state isn't this page's to
     * judge — its window never held the message — so `placedCardFilter` leaves it off and
     * the server's own dismissals judge the hit where it's counted (olderwalks). */
    unread: boolean;
  }

  /**
   * Whether `row` of list `id`, showing `shown` links, passes the page's own filters beyond the words:
   * under Links a link it shows, or its thread holding the link; and the author filter (`mine` as
   * `authorPasses` reads it). `#2507`: ONE rule for the loaded rows (`applySearch`) and the server's far
   * cards (`placedCardFilter`), so a far card stands exactly where its row would once loaded, and its
   * growth never gives way to a row the filter hides (liaison 1206).
   */
  function passesPageFilters(row: Element, id: string, shown: number, filters: PageFilters, mine?: boolean): boolean {
    const { links, author, linkThreads, unread } = filters;
    // A thread card stands for its thread, and a root in Main for its thread's
    // replies; in a thread or flat list every message answers for itself.
    const threadLinkHit = linkThreads !== null && (id === "thread-list"
      ? linkThreads.has(String(row.getAttribute("data-context-id")))
      : id === "discord-log" && deps.selectionView() === "main" && rowHeadsHitThread(row, linkThreads));
    return (!links || shown > 0 || threadLinkHit) && deps.authorPasses(row, author, mine) &&
      (!unread || rowUnread(row, id));
  }

  /**
   * `#2507`: the filters as a far card must pass them, or null while none is in force (Links off and
   * everyone chosen) or the page cannot judge a card. A card is judged as the row it would be once
   * loaded in the channel list: its links counted without drawing them, its author as the dress reads
   * it, and the same thread sets the pass builds.
   */
  function placedCardFilter(): ((row: Element) => boolean) | null {
    if (!searchField.open()) return null;
    const links = searchField.links();
    const author = deps.authorChoosing();
    if (!links && author === "everyone") return null;
    if ((links && !deps.shownLinkCount) || (author !== "everyone" && !deps.cardIsMine)) return null;
    const parsed = searchParsed(searchField.query());
    const filters: PageFilters = { links, author, linkThreads: null, unread: false };
    const matchNode = parsed.node !== null ? deps.expandLabelQuery(parsed.node) : null;
    return (row: Element) => {
      // A far hit answers for itself: any link in the default mode (hidden kinds
      // never gate it); under URLs only a link of a kind still shown, and the
      // typed query again over the URLs, since the server matched whole text.
      if (links && urlsOnly() && matchNode !== null && !rowMatches(row, matchNode, row.getAttribute("data-search"))) return false;
      const shown = !links ? 0 : urlsOnly() ? deps.shownLinkCount!(row) : rowHasLink(row) ? 1 : 0;
      return passesPageFilters(row, "discord-log", shown, filters,
        author !== "everyone" ? deps.cardIsMine!(row) : undefined);
    };
  }

  function applySearch(): void {
    const stands = deps.captureCredential?.() ?? (() => true);
    if (!stands()) return;
    // `#2200`: a settled pass whose every input is unchanged since a pass
    // earlier in the SAME task is not run again. Place-keeping after a
    // settled pass takes the reader to the newest, whose jump-clearing
    // redraw runs this pass a second time back-to-back (over every row);
    // nothing it reads can have moved within the task, and any later
    // pass — a new task, after a redraw or an arrival — always runs.
    const stampKey = [
      deps.searchKey(), deps.viewKey(), deps.side(), String(deps.selectedChannelId()),
      deps.selectionView(), deps.pinsOnly(), entireThreadsOn, unreadOnlyOn, searchField.marked(),
      deps.bucketOn ? ["main", "threads", "transcripts", "thread"].map((id) => String(deps.bucketOn!(id))).join() : "",
      deps.heldMessages().length,
    ].join("|");
    // Read runs are drawn on every pass, memo or not: their state (Fold
    // read, a pin landing in a folded run) is not the search's, and the
    // fold's label names it (`fold-pins-browser`).
    deps.applyReadRuns();
    if (settledStamp && settledStamp.live && settledStamp.key === stampKey) return;
    const stamp = { key: stampKey, live: true };
    settledStamp = stamp;
    if (typeof queueMicrotask === "function") queueMicrotask(() => { stamp.live = false; });
    else stamp.live = false;
    const node = searchField.open() ? searchParsed(searchField.query()).node : null;
    // `#1825`: matching sees the group-expanded query; identity/terms stay raw.
    const matchNode = node !== null ? deps.expandLabelQuery(node) : null;
    const typed = node !== null;
    const marking = searchField.open() ? searchParsed(searchField.marked()).terms : [];
    const replyHits = typed && deps.threading() && (deps.selectionView() === "main" || deps.selectionView() === "threads")
      ? threadsWithHits(matchNode) : null;
    const wholeThreads = typed && entireThreadsOn ? entireThreadHits(matchNode) : null;
    const links = searchField.open() && searchField.links();
    // `#1895`: under Links, the query against the links themselves, and the
    // threads holding a link, so cards and roots are judged by their threads.
    const linkThreads = links ? threadsWithLinks() : null;
    const author = deps.authorChoosing();
    const unread = searchField.open() && unreadOnlyOn;
    const filters: PageFilters = { links, author, linkThreads, unread };
    if (deps.gatheredParent() !== null && (typed || links || unread || deps.pinsOnly() || author !== "everyone")) deps.putRepliesBack();
    const scope = searchScope();
    let matched = 0;
    // `#3506`: what the words and filters chose before the bucket chips had
    // their say, so an emptied list isn't blamed on Unread only when a
    // deselected chip is what took the last row away.
    let chosen = 0;
    let loaded = 0;
    const buckets = { main: 0, threads: 0, transcripts: 0 };
    const tally = {
      linked: 0,
      kept: 0,
      saidLinked: 0,
      everywhere: new Map<string, number>(LINK_KINDS.map(({ kind }) => [kind, 0])),
      matching: new Map<string, number>(LINK_KINDS.map(({ kind }) => [kind, 0])),
    };
    const opened = openedGapIds(false);
    const openedCards = deps.openedCardGaps(false);
    for (const id of SEARCH_LISTS) {
      if (deps.side() && id === "transcript") continue;
      const list = el(id);
      const counts = scope.includes(id);
      for (const row of list.children) {
        // `#2200`: a server-placed row was judged by the server's search, so
        // this pass neither re-judges nor counts it — but it is no longer
        // exempt from the filter: it stands exactly when its bucket stands,
        // so a stale placed row of an edited query or a toggled-off bucket
        // never lingers in the timeline.
        // `#2551 search-fill-unfiltered`: an island's gap seam is no message and is never judged: it stands while the
        // search does, the control that fills the stretch it stands for (R2); a fill runs this pass on what it brings.
        if (row.hasAttribute("data-island-gap")) {
          setSearchHidden(row as SearchRow, false);
          continue;
        }
        // `#2426` R4: and a far result's seam with its card's bucket, never judged by the words.
        if (row.hasAttribute("data-server-hit") || row.hasAttribute("data-hit-seam")) {
          const bucket = row.getAttribute("data-bucket");
          const on = !deps.bucketOn || bucket === null ? null : deps.bucketOn(bucket);
          setSearchHidden(row as SearchRow, on === false);
          continue;
        }
        const text = row.getAttribute("data-search");
        // Whole messages by default: nothing is stripped, and any hyperlink
        // counts. Only URLs only draws the list, where hidden kinds apply.
        const drawn = links && urlsOnly() && text !== null ? deps.showRowLinks(row) : deps.takeDownRowLinks(row);
        const shown = links && text !== null ? (urlsOnly() ? drawn : rowHasLink(row) ? 1 : 0) : drawn;
        // `#2200`: judged once, here, and only while a search is typed (the
        // pass's old short-circuit): a second `rowMatches` per row per pass
        // re-renders bodies (the rendered-body test counts template parses).
        const direct = typed && text !== null && rowMatches(row, matchNode, text);
        const said = !typed || (text !== null && (direct ||
          (replyHits !== null &&
          (id === "thread-list" ? replyHits.has(String(row.getAttribute("data-context-id")))
            : id === "discord-log" && rowHeadsHitThread(row, replyHits))) ||
          (wholeThreads !== null && wholeThreads.size > 0 &&
            (id === "thread-list" ? wholeThreads.has(String(row.getAttribute("data-context-id")))
              : rowInHitThread(row, wholeThreads)))));
        // `#2200`: the bucket fold gates loaded rows too — a row stands only
        // when its bucket's chip stands. A row that stands only because a
        // reply of its thread matched is a Threads hit, not a Main one.
        const viaThread = !direct && replyHits !== null &&
          (id === "thread-list" ? replyHits.has(String(row.getAttribute("data-context-id")))
            : id === "discord-log" && rowHeadsHitThread(row, replyHits));
        const matchedRow = said && passesPageFilters(row, id, shown, filters);
        const hit = matchedRow && bucketPasses(row, viaThread);
        const revealed = !hit && text !== null && (id === "thread-list"
          ? openedCards !== null && openedCards.threads.has(String(row.getAttribute("data-context-id")))
          : inOpenedGap(row, opened));
        setSearchHidden(row as SearchRow, !(hit || revealed));
        markSearchHits(row as SearchRow, hit && text !== null ? marking : []);
        // `#1786`: rows the server search placed are not loaded messages, so
        // neither the denominator nor the match count speaks for them.
        if (counts && text !== null && !row.hasAttribute("data-absorbed") && !row.hasAttribute("data-server-hit")) {
          const weight = Math.max(1, idsOf(row).length);
          loaded += weight;
          const held = links ? (deps.linksOf ? deps.linksOf(row) : deps.heldLinks(row)) : [];
          if (held.length > 0) tally.linked += 1;
          if (shown > 0) tally.kept += 1;
          if (said && held.length > 0) tally.saidLinked += 1;
          for (const link of held) {
            tally.everywhere.set(link.kind, (tally.everywhere.get(link.kind) || 0) + 1);
            if (said) tally.matching.set(link.kind, (tally.matching.get(link.kind) || 0) + 1);
          }
          if (hit) matched += weight;
          if (matchedRow) chosen += weight;
          if (matchedRow) {
            // `#2200`: the loaded half of the fold, per disjoint bucket,
            // tallied BEFORE the bucket gate: an off bucket's chip still
            // says how many it holds, and toggling it on changes only which
            // cards stand, never the counts. Each message counts in its
            // own bucket (a root in Main, its replies in Threads), so the
            // breakdown is disjoint and sums to the fold's total.
            void viaThread;
            const messages = rowMessages(row);
            if (messages.length > 0) for (const message of messages) buckets[messageBucket(message)] += 1;
            else buckets.main += weight;
          }
        }
      }
    }
    drawSeams(el("discord-log"));
    drawSeams(el("pinned-log"));
    deps.drawCardGaps(el("thread-list"));
    deps.renderReplyLinks();
    // The pass has dressed every row; what follows only words the emptiness.
    deps.afterSearchPass?.();
    // `#1762 vibe-talk-server-hits-collapsed-line`. The signpost over the loaded
    // cards' matches: one element, shown while a search is typed and never
    // reworded here, so this pass pays nothing for it per keystroke.
    if (!deps.side()) {
      const sep = el("search-screen-sep");
      const show = typed && deps.view() === "discord";
      if (sep.hidden === show) sep.hidden = !show;
    }
    const pinned = deps.pinsOnly() && deps.view() === "discord";
    deps.setSearched({ matched, loaded, tally, pinned, buckets });
    renderSearchCount(typed, links, author !== "everyone", unread);
    if (deps.view() === "discord") deps.renderOlderControl();
    if (!deps.side()) renderSearchInAll();
    if (!deps.side()) deps.scheduleServerSearch();
    // Scheduling can forget nested here (`#3469`); this pass's counts
    // don't then word the emptiness of the cleared list.
    if (!stands()) return;
    // `#3506`: an emptied list under Unread only says so in the toggle's own
    // words, the other filters standing with it named too, because "none
    // match" alone would leave the reader to guess which filter emptied it.
    // The author filter over the cards is the one exception: it hides every
    // card whatever its read state, so its own explanation stays the true one.
    // A deselected bucket chip is the other: rows the filters chose are
    // standing behind a chip that says how many it holds, so the chips
    // already explain the empty list and no sentence blames the toggle.
    if (unread && matched === 0 && loaded > 0 &&
      !(author !== "everyone" && deps.view() === "discord" && deps.selectionView() === "threads")) {
      const sentence = chosen > 0 ? "" : unreadEmptySentence(typed, links, author, pinned);
      el("search-empty").textContent = sentence;
      el("search-empty").hidden = sentence === "";
      if (deps.replyDocked()) deps.placeInlineReply();
      else deps.placeRowsInPlaceAgain();
      return;
    }
    if (pinned) {
      const sentence = pinnedEmptySentence(loaded, matched, typed, links ? tally : null, author);
      el("search-empty").textContent = sentence;
      el("search-empty").hidden = sentence === "";
      return;
    }
    if (links) {
      const sentence = linksEmptySentence(loaded, tally, matched, author);
      el("search-empty").textContent = sentence;
      el("search-empty").hidden = sentence === "";
      return;
    }
    if (author !== "everyone") {
      const sentence = deps.view() === "discord" && deps.selectionView() === "threads"
        ? "This is a list of threads, and who wrote what is in their messages — open a thread to see it."
        : matched > 0 || loaded === 0 ? "" : deps.authorEmptySentence(author, typed, false);
      el("search-empty").textContent = sentence;
      el("search-empty").hidden = sentence === "";
      return;
    }
    const empty = !typed || matched > 0 || loaded === 0;
    if (!deps.searchWalkHeld()) setTextIfChanged(el("search-empty") as never, empty ? SEARCH_EMPTY_LOADED : searchEmptySentence(loaded));
    el("search-empty").hidden = empty;
    if (deps.replyDocked()) deps.placeInlineReply();
    else deps.placeRowsInPlaceAgain();
  }

  function searchInAllOffered(searched: SearchCount | null): boolean {
    return searched !== null && !searched.pinned && searched.matched === 0 && searched.loaded > 0 && searchField.open() &&
      !searchField.links() && deps.authorChoosing() === "everyone" && searchTyped(searchField.query()) &&
      deps.view() === "discord" && deps.threading() && !deps.sideColumnUp() && deps.selectionView() === "main";
  }

  function renderSearchInAll(): void {
    deps.inColumn(deps.mainColumn(), () => {
      const all = leftEl("search-in-all");
      const offered = searchInAllOffered(deps.mainColumnRecord().searched);
      if (all.hidden === offered) all.hidden = !offered;
    });
  }

  function searchInAll(): unknown {
    if (!deps.inColumn(deps.mainColumn(), () => searchInAllOffered(deps.mainColumnRecord().searched))) {
      renderSearchInAll();
      return undefined;
    }
    return deps.inColumn(deps.mainColumn(), () => deps.changeChannelView("flat"));
  }

  function searchEmptySentence(loaded: number): string {
    if (deps.view() !== "discord" || deps.selectionView() === "threads") return SEARCH_EMPTY_LOADED;
    const view = deps.channelViewWords();
    const reach = deps.historyReach();
    // `#2435 search-copy-with-placed-hits`: the server's older matches stand below as result cards
    // (the selected buckets' fresh hits), so "None match" alone would contradict them: say what the
    // browser's own search found and what stands below.
    const fold = deps.foldCounts ? deps.foldCounts() : null;
    const shownBelow = fold !== null && !fold.outsideSelected ? fold.freshSelected : 0;
    let said: string;
    if (shownBelow > 0) {
      said = `No match in the ${loaded} loaded message${loaded === 1 ? "" : "s"}; ` +
        `${shownBelow} older match${shownBelow === 1 ? "" : "es"} shown below.`;
    } else if (reach.whole && deps.historyReadToStart()) {
      said = `Searched all ${deps.messagesWords(loaded)} of ${view} in this browser, back to the first one` +
        `${reach.from === null ? "" : ` (${deps.searchMomentWords(reach.from)})`}. None match.`;
    } else if (reach.saved) {
      said = `Searched ${deps.messagesWords(loaded)} saved on this device${deps.reachBackWords(reach.from)}, not yet checked ` +
        "for gaps. None match.";
    } else if (reach.proven) {
      said = `Searched ${deps.messagesWords(reach.dense)} in this browser${reach.topLevel ? ":" : ","} ${deps.reachClause(reach)}. None match.`;
    } else {
      said = `Searched the ${deps.messagesWords(loaded)} loaded in this browser${deps.reachBackWords(deps.oldestLoadedMs())}. None match.`;
    }
    // `#2251 vibe-talk-search-current-view-scope`: not in a thread. Its search is the thread's, and
    // the server is asked over its whole cache from the newest, the bucket row naming what main and
    // the other threads hold, so "does not reach yet" would be false beside those offers.
    // `#2269 vibe-talk-search-reach-sentence-beside-server-hits`: nor once the server's search has
    // answered these words over the channel's whole history; the sentence is true only of the
    // browser's own search, and the chips and count already say what the server found.
    const serverReached = typeof deps.serverAnsweredWholeHistory === "function" && deps.serverAnsweredWholeHistory();
    if (deps.holdsWholeHistory() && deps.selectionView() !== "thread" && !serverReached) {
      said += " This server holds the complete history of this channel, which this search does not reach yet.";
    }
    if (deps.threading() && deps.selectionView() === "main") return `${said} ${MAIN_REPLIES_SEARCHED}`;
    if (deps.hidingRead() && !deps.threading()) return `${said} Hide read is on — press h for Show read to search older messages.`;
    return said;
  }

  /**
   * `#3506`: the count, and the line its long form takes, written together.
   *
   * The long form gets its own line under the field in a two-row column
   * (`#2200`), so the bar grows when the server's older hits land and
   * shrinks when they go. Nothing used to price that line: the bucket
   * panel, the hung discs and the list's head all stood where the
   * two-row bar had left them, and a 600px typed search drew the bar
   * 12px into the panel. The screen names the line now
   * (`data-search-count-line`, 09-to-do-view.css sizes every piece of
   * chrome under the bar from it), and a change to it goes through the
   * head hold both scrollers share, so counts landing move no reader
   * (`#1899`, `#2256`). Words alone never take that path: this render
   * runs per settled pass, and only the line arriving or going is a
   * change of room.
   */
  function writeSearchCount(text: string, long: boolean): void {
    const countEl = el("search-count");
    const screen = el("screen-main");
    const line = long && text !== "";
    const mutate = (): void => {
      const form = line ? "found" : "";
      if (countEl.getAttribute("data-form") !== form) countEl.setAttribute("data-form", form);
      if (screen.hasAttribute("data-search-count-line") !== line) {
        screen.toggleAttribute("data-search-count-line", line);
      }
      // Written only on change: an unchanged assignment still invalidates.
      setTextIfChanged(countEl as never, text);
    };
    if (screen.hasAttribute("data-search-count-line") !== line && deps.holdingHeadChange) {
      deps.holdingHeadChange(mutate);
    } else {
      mutate();
    }
  }

  function renderSearchCount(typed: boolean, links: boolean, author: boolean = false, unread: boolean = false): void {
    if (deps.threadListOnScreen()) {
      sayCardCount();
      return;
    }
    // `#2200`: in a thread view under a standing search, the first result
    // stands below the chip panel. The thread header stands over the
    // list there, and both the carried scroll and the entry's own
    // landing can leave results under the panel (only their last lines
    // showing), so this is checked on every pass.
    // `#2258`: park only when the panel actually covers part of the row
    // (its rect straddles the panel's bottom), and only once per search
    // and row. A row wholly above the screen (a server hit inserted
    // above the reader) is not covered; parking it moved the row being
    // read at the answer. Re-parking after a redraw's scroll restore
    // undid the first park painted a one-frame move at the server ask.
    if (!searchField.open()) parkedFor = "";
    if (deps.selectionView() === "thread" && deps.intoView && searchField.open()) {
      const panel = el("search-bucket-row");
      const first = [...el("discord-log").children].find((row) => isMessageRow(row) && rowShown(row));
      if (first && panel && !panel.hidden) {
        const rect = first.getBoundingClientRect();
        const panelBottom = panel.getBoundingClientRect().bottom;
        const key = `${deps.searchKey()}|${first.getAttribute("data-id") || ""}`;
        if (rect.top < panelBottom - 1 && rect.bottom > panelBottom && key !== parkedFor) {
          parkedFor = key;
          deps.intoView(first, "start");
        }
      }
    }
    const left = deps.mainColumnRecord().searched;
    if (!left) return;
    const counted = [left, ...(deps.sideShowing() && deps.sideColumnRecord().searched && !left.pinned ? [deps.sideColumnRecord().searched as SearchCount] : [])];
    if (links) {
      deps.renderLinkKindCounts(new Map<string, number>(LINK_KINDS.map(({ kind }) =>
        [kind, counted.reduce((sum, one) => sum + (one.tally.matching.get(kind) || 0), 0)])));
    }
    const matched = counted.reduce((sum, one) => sum + one.matched, 0);
    const loaded = counted.reduce((sum, one) => sum + one.loaded, 0);
    const filtering = typed || links || author || unread;
    // `#2200`: while the bucket fold stands, the first number is the sum
    // of the SELECTED chips, and the number of result cards the selected
    // buckets stand in the timeline. When the server brought hits beyond
    // the loaded set, the line says so in the owner's words — "5 found
    // (4 loaded, 1 older)" — never "5 of 4 loaded".
    // `#2507` (review F6): under Links too — the fold's fresh half is the hits Links passes now, so the
    // line says what the chips say (it said "0 of 50 loaded" while 25 cards and "25 in main" stood).
    const fold = deps.foldCounts ? deps.foldCounts() : null;
    // The long form ("N found (L loaded, M older)") gets its own line
    // under the field on a phone (liaison, #2200); the short form keeps
    // its corner.
    // `#2251`: in a thread view with an outside chip turned on, the line
    // says how much of the count is this thread's and how much came from
    // elsewhere — those cards are not "older", they are another scope's.
    const outside = fold !== null ? fold.outsideSelected || 0 : 0;
    const long = filtering && !left.pinned && fold !== null && (fold.freshSelected > 0 || outside > 0);
    writeSearchCount(left.pinned
      ? (!filtering ? `${loaded} pinned` : `${matched} of ${loaded} pinned`)
      : (!filtering ? "" : fold !== null
        ? (outside > 0
          ? `${fold.total} found (${fold.total - outside} in this thread, ${outside} elsewhere)`
          : fold.freshSelected > 0
          // `#2435`: a zero part is dropped ("4 found (4 older)"); "0 loaded" read as results gone.
          ? `${fold.total} found (${fold.loadedSelected > 0 ? `${fold.loadedSelected} loaded, ` : ""}${fold.freshSelected} older)`
          : `${fold.total} of ${loaded} loaded`)
        : `${matched} of ${loaded} loaded`), long);
  }

  function refreshSearchCount(): void {
    renderSearchCount(searchField.open() && searchTyped(searchField.query()), searchField.open() && searchField.links(),
      deps.authorChoosing() !== "everyone", searchField.open() && unreadOnlyOn);
  }

  function sayCardCount(): void {
    // `#3506`: Unread only chooses cards with nothing typed, so the count
    // stands for it as it stands for words.
    const choosing = searchField.open() && (searchTyped(searchField.query()) || unreadOnlyOn);
    const { cards, shown } = deps.cardCount();
    // `#3508 mobile-thread-list-blank`: the cards' count is the short form,
    // and it says so. A search carried here from All kept the long form's
    // mark (`data-form="found"`, `#2200`), so "1 of 3 threads" took a line
    // of its own under the field and the search bar grew a third row into
    // the bucket panel below it.
    writeSearchCount(choosing ? `${shown} of ${cards} thread${cards === 1 ? "" : "s"}` : "", false);
  }

  /**
   * `#3506`: what an emptied list says under Unread only. The other filters
   * standing with it are named, and the loaded set is named too, since the
   * server's older hits can still be standing below this sentence.
   */
  function unreadEmptySentence(typed: boolean, links: boolean, author: string, pinned: boolean): string {
    if (deps.view() === "discord" && deps.selectionView() === "threads" && !pinned) {
      return typed ? "No unread threads loaded so far match that search." : "No unread threads among the threads loaded so far.";
    }
    const whose = author === "mine" ? " of yours" : author === "theirs" ? " from anyone else" : "";
    const what = `unread ${pinned ? "pinned " : ""}messages${whose}${links ? " with a link" : ""}`;
    const where = pinned ? " in this channel" : " loaded so far";
    return typed ? `No ${what}${where} match that search.` : `No ${what}${where}.`;
  }

  function pinnedEmptySentence(loaded: number, matched: number, searching: boolean, tally: SearchCount["tally"] | null = null, author: string = "everyone"): string {
    if (loaded > 0) {
      if (tally !== null && tally.linked === 0) return "None of this channel's pinned messages has a link.";
      if (tally !== null && tally.kept === 0) {
        return `None of this channel's pinned messages has a link left once ${deps.hiddenKindNames(tally.everywhere)} ` +
          "are hidden — turn them back on under the Links button.";
      }
      if (matched > 0) return "";
      if (author !== "everyone" && tally === null) return deps.authorEmptySentence(author, searching, true);
      if (!searching) return "";
      if (tally === null) return "None of this channel's pinned messages match that search.";
      return tally.saidLinked > 0 && deps.hiddenKindNames(tally.matching)
        ? "None of this channel's pinned messages with a link match that search once " +
          `${deps.hiddenKindNames(tally.matching)} are hidden.`
        : "None of this channel's pinned messages with a link match that search.";
    }
    if (deps.pinProblem()) return `This channel's pinned messages could not be loaded: ${deps.pinProblem()}`;
    if (deps.pinRevision() === null || deps.pinChannel() !== deps.currentChannelId()) return "Loading this channel's pinned messages…";
    return "No pinned messages in this channel yet — pin one from its ⋯ menu.";
  }

  function linksEmptySentence(loaded: number, tally: SearchCount["tally"], matched: number, author: string = "everyone"): string {
    if (deps.view() === "discord" && deps.selectionView() === "threads") {
      return "This is a list of threads, and links are in their messages — open a thread to see its links.";
    }
    if (loaded === 0) return "";
    if (tally.linked === 0) return "No links in the messages loaded so far.";
    if (tally.kept === 0) {
      return `No links left once ${deps.hiddenKindNames(tally.everywhere)} are hidden — turn them back on under the Links button.`;
    }
    if (matched > 0) return "";
    if (author !== "everyone" && !searchTyped(searchField.query())) {
      return author === "mine" ? "None of your messages loaded so far has a link." :
        "None of the messages from anyone else loaded so far has a link.";
    }
    return tally.saidLinked > 0 && deps.hiddenKindNames(tally.matching)
      ? `None of the loaded messages with a link match that search once ${deps.hiddenKindNames(tally.matching)} are hidden.`
      : "None of the loaded messages with a link match that search.";
  }

  function listEmptied(): boolean {
    return !el("search-empty").hidden;
  }

  function hitMark(text: string): HTMLElement {
    const mark = document.createElement("mark");
    mark.className = SEARCH_HIT_CLASS;
    mark.textContent = text;
    return mark;
  }

  function markHitsIn(part: Element, terms: string[]): HTMLElement[] {
    const marks: HTMLElement[] = [];
    for (const run of textRunsOf(part as never) as Array<Array<{ node: Node; own: boolean }>>) {
      const texts = run.map((piece) => String(piece.node.textContent));
      const ranges = textHits(texts.join(""), terms) as Array<[number, number]>;
      if (ranges.length === 0) continue;
      let from = 0;
      let next = 0;
      run.forEach((piece, index) => {
        const text = texts[index] as string;
        const to = from + text.length;
        while (next < ranges.length && (ranges[next] as [number, number])[1] <= from) next += 1;
        const pieces: Node[] = [];
        let cursor = 0;
        for (let at = next; at < ranges.length && (ranges[at] as [number, number])[0] < to; at += 1) {
          const a = Math.max((ranges[at] as [number, number])[0], from) - from;
          const b = Math.min((ranges[at] as [number, number])[1], to) - from;
          if (a > cursor) pieces.push(document.createTextNode(text.slice(cursor, a)));
          const mark = hitMark(text.slice(a, b));
          pieces.push(mark);
          marks.push(mark);
          cursor = b;
        }
        from = to;
        if (pieces.length === 0) return;
        if (cursor < text.length) pieces.push(document.createTextNode(text.slice(cursor)));
        if (piece.own) {
          (piece.node as Element).replaceChildren(...pieces);
          return;
        }
        const parent = piece.node.parentNode as Node;
        for (const made of pieces) parent.insertBefore(made, piece.node);
        parent.removeChild(piece.node);
      });
    }
    return marks;
  }

  function unmarkHits(marks: HTMLElement[]): void {
    const parents = new Set<Node>();
    for (const mark of marks) {
      const parent = mark.parentNode;
      if (!parent) continue;
      parents.add(parent);
      parent.replaceChild(document.createTextNode(String(mark.textContent)), mark);
    }
    for (const parent of parents) {
      const kids = [...parent.childNodes];
      if (kids.every((kid) => kid.nodeType === 3)) {
        const text = kids.map((kid) => kid.textContent).join("");
        (parent as Element).replaceChildren();
        parent.textContent = text;
        continue;
      }
      let joined: Node | null = null;
      for (const kid of kids) {
        if (kid.nodeType !== 3) {
          joined = null;
        } else if (joined === null) {
          joined = kid;
        } else {
          joined.textContent = `${joined.textContent}${kid.textContent}`;
          parent.removeChild(kid);
        }
      }
    }
  }

  function excerptSource(row: SearchRow): string {
    const messages = rowMessages(row);
    if (messages.length) return messages.map((m) => deps.messageText(m)).join("\n");
    return typeof row.linkText === "string" ? row.linkText : "";
  }

  function searchExcerpt(text: string, terms: string[]): HTMLElement | null {
    const hits = textHits(text, terms) as Array<[number, number]>;
    const firstBreak = text.indexOf("\n");
    const shown = Math.min(firstBreak < 0 ? text.length : firstBreak, EXCERPT_SURELY_SHOWN);
    const late = hits.filter(([, end]) => end > shown);
    if (late.length === 0) return null;
    const edge = (at: number, step: number): number => {
      let to = at;
      for (let moved = 0; moved < 12 && to > 0 && to < text.length && !/\s/.test(text[step < 0 ? to - 1 : to] as string); moved += 1) {
        to += step;
      }
      return /\s/.test(text[step < 0 ? to - 1 : to] || " ") ? to : at;
    };
    const places: Array<{ from: number; to: number }> = [];
    for (const [start, end] of late) {
      const from = start - EXCERPT_CONTEXT <= 0 ? 0 : edge(start - EXCERPT_CONTEXT, -1);
      const to = end + EXCERPT_CONTEXT >= text.length ? text.length : edge(end + EXCERPT_CONTEXT, 1);
      const last = places[places.length - 1];
      if (last && from <= last.to) last.to = Math.max(last.to, to);
      else places.push({ from, to });
    }
    const line = document.createElement("div");
    line.className = "search-excerpt";
    const lead = document.createElement("span");
    lead.className = "sr-only";
    lead.textContent = "Further down: ";
    line.append(lead);
    places.slice(0, EXCERPT_PLACES).forEach((place, index) => {
      if (index > 0) line.append(document.createTextNode(" · "));
      const words = text.slice(place.from, place.to).replace(/\s+/g, " ");
      const said = document.createElement("span");
      said.className = "search-excerpt-place";
      said.textContent = `${place.from > 0 ? "…" : ""}${words.trim()}${place.to < text.length ? "…" : ""}`;
      line.append(said);
    });
    const more = places.slice(EXCERPT_PLACES).reduce((sum, place) =>
      sum + hits.filter(([start, end]) => start >= place.from && end <= place.to).length, 0);
    if (more > 0) {
      const tail = document.createElement("span");
      tail.className = "search-excerpt-more";
      tail.textContent = ` +${more} more`;
      line.append(tail);
    }
    for (const said of [...line.children].filter((kid) => classWords(kid as never).includes("search-excerpt-place"))) {
      markHitsIn(said, terms);
    }
    return line;
  }

  function markSearchHits(row: SearchRow, terms: string[]): void {
    const key = terms.join("\u0000");
    const links = row.linkView && row.linkView.node && row.linkView.node.parentNode === row ? row.linkView.node : null;
    const held = row.searchMarks;
    if (held ? held.key === key && held.links === links : key === "") return;
    if (held) {
      unmarkHits(held.marks);
      for (const anchor of held.outlined) setClassWord(anchor as never, SEARCH_HIT_LINK_CLASS, false);
      if (held.author && held.author.hasAttribute("data-search-hit")) held.author.removeAttribute("data-search-hit");
      if (held.excerpt && held.excerpt.parentNode === row) row.removeChild(held.excerpt);
      row.searchMarks = null;
    }
    if (key === "") return;
    const { parts, author } = findableParts(row as never) as { parts: Element[]; author: Element | null };
    const outlined = (anchorsAmong(parts as never) as Element[]).filter((anchor) => {
      const href = String(anchor.getAttribute("href") || "").toLowerCase();
      const words = (anchor.childNodes.length ? renderedText(anchor as HTMLElement) : String(anchor.textContent)).toLowerCase();
      return terms.some((term) => searchTermMatches(href, term) && !searchTermMatches(words, term));
    });
    for (const anchor of outlined) setClassWord(anchor as never, SEARCH_HIT_LINK_CLASS, true);
    const marks = parts.flatMap((part) => markHitsIn(part, terms));
    const named = author && terms.some((term) => searchTermMatches(String(author.textContent).toLowerCase(), term)) ? author : null;
    if (named) named.setAttribute("data-search-hit", "");
    const entry = row.foldEntry;
    const excerpt = entry ? searchExcerpt(excerptSource(row), terms) : null;
    if (excerpt && entry) {
      excerpt.hidden = !deps.isFolded(entry as never);
      const after = [...row.children].find((kid) => classWords(kid as never).includes("elided")) || entry.body;
      row.insertBefore(excerpt, after.nextSibling);
    }
    row.searchMarks = { key, links, marks, outlined, author: named, excerpt };
  }

  const rowsChosen = (): boolean => deps.readRunsSuspended();
  const openedGaps = deps.language.openedGaps;

  function openedGapIds(create: boolean): Set<string> | null {
    return openedGaps.ids(deps.searchKey(), JSON.stringify([deps.viewKey(), deps.side(), String(deps.selectedChannelId())]), create) as Set<string> | null;
  }

  const seamLines: SeamLines = createSeamLines({
    gapListener: (row: never, below: boolean, line: never) => deps.inThisColumn((event: Event) => {
      if (event) event.stopPropagation();
      const lineEl = line as unknown as HTMLElement & { gapUnpack?: boolean; gapCards?: boolean };
      const focused = document.activeElement === lineEl && lineEl.matches(":focus-visible");
      const first = lineEl.gapUnpack ? deps.openUnpackGap(row as unknown as Element, below)
        : lineEl.gapCards ? deps.openCardGap(row as unknown as Element, below) : openSearchGap(row as unknown as Element, below);
      if (first) {
        // `#2200` seam landing: what was just opened stands fully in view —
        // through the scroll owner, whose scroll-margin stops it below the
        // floating chip panel, never under it with only its last line
        // showing. (Before: the row was only refocused, preventScroll, so
        // an opened run's first row could sit under the panel.)
        // `#2552` (liaison 1262): not for a search gap. There the press holds the
        // pressed line's place and the opened rows grow below it in place; the
        // reader scrolls to them. Landing the first opened row at the head
        // would move what stands above the stretch — the very jump the press
        // must not make. Card and unpack gaps keep the landing as they are.
        const searchGap = !lineEl.gapUnpack && !lineEl.gapCards;
        if (!searchGap && deps.intoView) deps.intoView(first, "start");
        if (focused) {
          first.setAttribute("tabindex", "-1");
          first.focus({ preventScroll: true });
        }
      }
    }) as never,
  });
  const { seamDrawn, placeSeam } = seamLines;

  function inOpenedGap(row: Element, opened: Set<string> | null): boolean {
    if (!opened || opened.size === 0) return false;
    const held = idsOf(row);
    return held.length > 0 && held.every((id) => opened.has(id));
  }

  function openSearchGap(row: Element, below: boolean): HTMLElement | null {
    const list = row.parentNode;
    if (!list) return null;
    // `#2502`: the stretch a gap's line counts ends at a far card, its seam or an island's gap seam; so does what its
    // press shows.
    const rows = [...list.children].filter((one) => (isMessageRow(one) && !one.hasAttribute("data-card")) || isSearchBarrier(one)) as HTMLElement[];
    const at = rows.indexOf(row as HTMLElement);
    if (at < 0) return null;
    const opened = openedGapIds(true);
    if (!opened) return null;
    let first: HTMLElement | null = null;
    const take = (one: HTMLElement): void => {
      for (const id of idsOf(one)) opened.add(id);
      if (first === null || !below) first = one;
    };
    const ends = (one: HTMLElement): boolean => isSearchBarrier(one) || rowShown(one);
    if (below) {
      for (let next = at + 1; next < rows.length && !ends(rows[next] as HTMLElement); next += 1) take(rows[next] as HTMLElement);
    } else {
      for (let next = at - 1; next >= 0 && !ends(rows[next] as HTMLElement); next -= 1) take(rows[next] as HTMLElement);
    }
    if (first === null) return null;
    if (deps.screen() === "main" && deps.view() === "discord") {
      // `#2552 search-gap-press-moves-reader` (owner rule 370): a press holds the
      // pressed line's place — what stands just above the opened stretch. For a line
      // below its row that is the row itself; for a line above its row it is the drawn
      // thing standing before that row. The page's reading row is not the anchor here:
      // the reader's hand just named the place. The opened rows grow below it.
      let anchor: Element = row;
      if (!below) {
        let before = row.previousElementSibling;
        while (before && before.getClientRects().length === 0) before = before.previousElementSibling;
        if (before) anchor = before;
      }
      if (deps.preservingScrollAt) deps.preservingScrollAt(anchor, applySearch);
      else deps.preservingScroll(applySearch, "other");
    } else applySearch();
    return first;
  }

  /** `#2502`: the mark on a seam folded into the seam standing just before it (hidden by the stylesheet). */
  const SEAM_MERGED = "data-seam-merged";

  /**
   * `#2502 search-unmatched-count-spans-cards`: whether `row` ends a hidden stretch of the list: a far search
   * card standing in this channel, a far card's seam, or an island's gap seam. Between two held rows on its two
   * sides, messages were never loaded, so no count or press runs across it.
   */
  function isSearchBarrier(row: Element): boolean {
    return row.getAttribute("data-server-hit") === "card" || row.hasAttribute("data-hit-seam") || row.hasAttribute("data-island-gap");
  }

  /** `#2502`: whether a barrier stands on screen: not hidden by its bucket, and not merged into the seam before it. */
  function barrierStands(row: Element): boolean {
    return !(row as HTMLElement).hidden && !classWords(row as SearchRow).includes("search-hidden") && !row.hasAttribute(SEAM_MERGED);
  }

  /**
   * `#2502` (liaisons 1222, 1247): two "Messages not loaded" seams (a far card's seam above or below it, an island's
   * gap seam) with nothing loaded between them stand for one unloaded stretch. The first stays; each next one is
   * marked merged, hidden by the stylesheet but kept by the module that owns it, and every pass draws it again, so a
   * filter change or a load that puts something between them shows it once more. The one that stays is a live tap:
   * a far card's seam grows its card, an island's gap seam fills toward the reader (R2; it stands during a search
   * since `#2551`, whose fill runs the search pass on what it brings).
   */
  function collapseSeams(list: HTMLElement): void {
    if (list.id !== "discord-log") return;
    let open = false;
    for (const row of [...list.children]) {
      if (row.hasAttribute("data-hit-seam") || row.hasAttribute("data-island-gap")) {
        const standing = !(row as HTMLElement).hidden && !classWords(row as SearchRow).includes("search-hidden");
        const merge = standing && open;
        if (merge !== row.hasAttribute(SEAM_MERGED)) {
          if (merge) row.setAttribute(SEAM_MERGED, "");
          else row.removeAttribute(SEAM_MERGED);
        }
        if (standing) open = true;
        continue;
      }
      // Anything loaded between two seams (a held row, shown or hidden, or a placed card) keeps them apart.
      if (isMessageRow(row) || row.hasAttribute("data-server-hit")) open = false;
    }
  }

  function rowDay(row: SearchRow): number | null {
    const gathered = row.getAttribute("data-coalesce");
    if ((gathered !== null && gathered !== "parent") || row.hasAttribute("data-stack-under")) return null;
    const sent = rowSentMs(row);
    return Number.isFinite(sent) ? dayKeyOf(new Date(sent)) : null;
  }

  interface Seam { kind: string; words: string }

  function seamsFor(list: HTMLElement): { rows: SearchRow[]; drawn: SearchRow[]; wanted: Map<SearchRow, { above: Seam | null; below: Seam | null }>; runDays: Map<SearchRow, string>; today: number } {
    // `#1786`: server-placed rows open no gaps of their own and count in none.
    const children = [...list.children] as SearchRow[];
    const rows = children.filter((row) => isMessageRow(row) && !row.hasAttribute("data-card") && !row.hasAttribute("data-server-hit"));
    const gaps = rowsChosen();
    const clock = dayClock();
    // `#2502`: while a filter chooses rows, a far card, its seam and an island's gap seam end a hidden stretch,
    // so no "unmatched" count runs across them.
    const held = new Set<Element>(rows);
    const planned = gaps ? children.filter((row) => held.has(row) || (isSearchBarrier(row) && barrierStands(row))) : rows;
    const plan = seamPlan(planned.map((row) => (held.has(row) ? {
      role: row.getAttribute("data-read-run"), shown: rowShown(row), day: rowDay(row), count: idsOf(row).length,
    } : { role: null, shown: false, day: null, count: 0, barrier: true })) as never, gaps, clock as never) as {
      wanted: Map<number, { above: Seam | null; below: Seam | null }>; runDays: Map<number, string>;
    };
    const wanted = new Map<SearchRow, { above: Seam | null; below: Seam | null }>();
    for (const [at, lines] of plan.wanted) wanted.set(planned[at] as SearchRow, lines);
    const runDays = new Map<SearchRow, string>();
    for (const [at, days] of plan.runDays) runDays.set(planned[at] as SearchRow, days);
    // Lines are drawn (and taken away) on every barrier too: one that stopped standing keeps none.
    const drawn = gaps ? children.filter((row) => held.has(row) || isSearchBarrier(row)) : rows;
    return { rows, drawn, wanted, runDays, today: (clock as { today: number }).today };
  }

  const seamsDrawnOn = new WeakMap<object, number>();
  const timesWordedOn = new WeakMap<object, string>();

  function rewordRowTimes(list: HTMLElement, rows: SearchRow[], today: number): void {
    // A row's words are reworded when the day turns, and when the device's zone moves under
    // them (`#1229 keyed-row-patching`: a kept row is not redrawn, so its time would otherwise
    // keep the zone it was drawn in).
    const wording = `${today}|${new Date().getTimezoneOffset()}`;
    const was = timesWordedOn.get(list);
    timesWordedOn.set(list, wording);
    if (was === undefined || was === wording) return;
    for (const row of rows) {
      const node = rowTime(row as never) as HTMLElement | null;
      if (node) setTextIfChanged(node as never, messageTimeLabel({ timestamp: node.getAttribute("datetime") } as never));
    }
  }

  function drawSeams(list: HTMLElement): void {
    collapseSeams(list);
    const { rows, drawn, wanted, runDays, today } = seamsFor(list);
    seamsDrawnOn.set(list, today);
    rewordRowTimes(list, rows, today);
    const none = { above: null, below: null };
    const changed = drawn.some((row) => {
      const want = wanted.get(row) || none;
      return !seamDrawn(row as never, want.above as never, false) || !seamDrawn(row as never, want.below as never, true) ||
        (runDays.has(row) && deps.runDaysOf(row) !== runDays.get(row));
    });
    if (!changed) return;
    const apply = (): void => {
      for (const row of drawn) {
        const want = wanted.get(row) || none;
        placeSeam(row as never, want.above as never, false);
        placeSeam(row as never, want.below as never, true);
        if (runDays.has(row) && deps.runDaysOf(row) !== runDays.get(row)) {
          row.runDays = runDays.get(row);
          deps.placeInReadRun(row, "head", deps.readRunCount(row));
        }
      }
    };
    if (!deps.side() && !deps.changing() && deps.screen() === "main" && deps.view() === "discord" && list === deps.visibleList()) {
      const held = deps.currentFilterHold();
      if (held !== null) {
        apply();
        if (held.row !== null) deps.keepFilterHold();
      } else {
        deps.preservingScroll(apply, "other");
      }
    } else {
      apply();
    }
  }

  /**
   * `#2251 vibe-talk-search-current-view-scope`: the field names its scope — the
   * view it is opened over ("Search this thread", "Search All", ...) — in its
   * placeholder and at the head of its accessible name, read from the main
   * column (the one bar searches both columns). Written only on change: this
   * runs on every view change, never per keystroke.
   */
  function renderSearchScope(): void {
    const words = deps.inColumn(deps.mainColumn(), () => searchScopeWords({
      screenView: deps.view(),
      transcripts: deps.transcriptsOpen ? deps.transcriptsOpen() : false,
      threadList: deps.threadListOnScreen(),
      columns: deps.sideColumnUp(),
      view: deps.selectionView(),
    }));
    const field = el("search-field");
    if (field.getAttribute("placeholder") !== words) field.setAttribute("placeholder", words);
    const label = `${words}; Enter searches older messages; Up and Down recall previous searches`;
    if (field.getAttribute("aria-label") !== label) field.setAttribute("aria-label", label);
  }

  function seamsAfterMidnight(): void {
    const today = (dayClock() as { today: number }).today;
    for (const list of [el("discord-log"), el("pinned-log")]) {
      const drawn = seamsDrawnOn.get(list);
      if (drawn !== undefined && drawn !== today) drawSeams(list);
    }
  }

  return {
    markSearchSoon, markSearchNow, searchParsed, searchTyped, searchIdentity, searchable,
    applySearch, applySearchFast, searchInAll, renderSearchInAll, renderSearchCount, refreshSearchCount,
    listEmptied, drawSeams, seamsAfterMidnight, openSearchGap, inOpenedGap,
    rowsChosen, rowDay, markSearchHits, messageMatches, threadsWithHits, rowMatches,
    linkTerms, threadsWithLinkHits, threadsWithLinks, rowLinkMatch, rowHasLink,
    setEntireThreads: (on: boolean) => { entireThreadsOn = on; },
    entireThreads: () => entireThreadsOn,
    setUnreadOnly: (on: boolean) => { unreadOnlyOn = on; },
    unreadOnly: () => unreadOnlyOn,
    sayCardCount, openedGaps, renderSearchScope, placedCardFilter,
    placeSeam: (row: Element, seam: unknown, below: boolean) => placeSeam(row as never, seam as never, below),
    seamDrawn: (row: Element, seam: unknown, below: boolean) => seamDrawn(row as never, seam as never, below),
  };
}
