// Drawing a channel row (`#624 voice-page-modularity`, moved from the legacy script into
// view/channel): empty messages left out, split posts drawn as one, a row's frame and everything
// on it — fold, Reply, its ⋯ menu, Done — the menu's closing, marking read through a row, copying
// a message or its address, and the channel's summary line. Why each behaves as it does is told
// where the legacy script held them. Opening a reply stays the page's (`openReply`, injected);
// the reply box is not this owner's.

import type { ScrollCause } from "./scrollkeep.ts";
import type { Message } from "../../contract/index.ts";
import {
  BLANK_TEXT, combinedContent, isNoise, joinsGroup, reactionText, rowEdited,
  rowReactions, upstreamAppUrlOf, upstreamUrlOf,
} from "../../present/rows/index.ts";
import { classWords, copyText, nodeWithin, setClassWord } from "../dom/index.ts";
import { editedTitle, messageDate, messageTimeLabel, shortLocalTime } from "../../present/time/index.ts";
import { createRowMenus } from "./rowmenu.ts";
import type { RowMenus } from "./rowmenu.ts";
import { renderedText } from "./text.ts";
import { dressSystemMark, isPlacedHit, patchRows, rowMessages, systemChip } from "./rows.ts";
import type { DressPass } from "./rowdress.ts";
import { isSystemMessage, systemKind } from "../../core/channels/index.ts";
import type { ReplyTally } from "../../core/channels/index.ts";
import { EDITED_MARK, timeNode } from "./time.ts";

/** Most ids one dismissal request carries; the server refuses a larger batch. */
export const DISMISS_BATCH = 1000;

/** What the render pass asks of the page, beyond drawing one row. */
export interface ChannelRenderPassDependencies {
  side(): boolean;
  quickReplyHolds(area: HTMLElement): boolean;
  filterChanging(): boolean;
  currentFilterHold(): unknown;
  holdingRows(act: () => void): void;
  syncPinnedList(): void;
  arrangeChannelRows(): void;
  selectedChannelId(): string;
  answeredBy(rows: readonly Element[], viewing: string): Set<string>;
  noteAuthor(channel: unknown, authorId: string | null, author: string | null, bot: boolean): boolean;
  keepSeenAuthors(): void;
  settingsChannelValue(): string;
  renderIdentityList(): void;
  replyTally(): ReplyTally;
  drawingAll(): boolean;
  markListView(): void;
  dressChannelRow(row: HTMLElement, pass: DressPass): void;
  selectionView(): string;
  drawLinkedMark(row: HTMLElement): void;
  renderReplyLinks(): void;
  renderOutgoingMessages(): void;
  renderNoiseCount(): void;
  applyReadRuns(): void;
  rowsChosen(): boolean;
  drawSeams(list: HTMLElement): void;
  placeBookmarkLine(): void;
  paintSideThreadCard(tally: ReplyTally): void;
  paintThreadCard(card: HTMLElement, choice: unknown, tally: ReplyTally): void;
  leftEl(id: string): HTMLElement;
  openThreadChoice(): unknown;
  paintAllThreadFocus(): void;
  dressedAfter(): boolean;
  dressUnpackedRows(): void;
  paintReadingCards(): void;
  mainRowsOnScreen(): boolean;
  renderSideCards(): void;
  replyState(): { docked: unknown; pending: unknown };
  placeInlineReply(): void;
  reopenPendingReply(): void;
}

/** A drawn channel row, carrying what drawing it put on it. */
type ChannelRow = HTMLElement & {
  messages?: Message[];
  replyButton?: HTMLButtonElement;
  foldEntry?: unknown;
};

/** What drawing a row asks of the page. */
export interface ChannelRowsDependencies extends ChannelRenderPassDependencies {
  byId(id: string): HTMLElement;
  /**
   * `#2276 vibe-talk-client-debug-mode`: the debug mode's span helper, where the page wires one
   * (absent, or the mode off: just the call). A thin wrap around existing calls, nothing more.
   */
  debugSpan?<T>(name: string, fn: () => T): T;
  /** `#2276`: an aggregated span for per-row work (absent: just the calls). */
  debugTally?(name: string): { run<T>(fn: () => T): T; close(): void };
  /** `#2276`: count rows dressed against the running span (absent: nothing). */
  debugNote?(counter: "rows", n: number): void;
  inThisColumn<A extends unknown[]>(fn: (...args: A) => void): (...args: A) => void;
  threadOf(message: unknown): string | null;
  heldThreads(): Array<{ root?: { id?: unknown } | null; reply_count?: number } | null>;
  heldMessages(): Message[];
  hideEmptyOn(): boolean;
  combineOn(): boolean;
  listedMessages(): Message[];
  preservingScroll(fn: () => void, cause?: ScrollCause): void;
  renderScrollTools(): void;
  renderBodyInto(body: HTMLElement, messages: Message[]): void;
  headingOf(message: Message): unknown;
  restatedMarked(first: Element): boolean;
  headingLength(heading: unknown, extra: number): string;
  headingPieces(heading: unknown): Node;
  clipboard(): unknown;
  replyArrow(li: HTMLElement): Node;
  pinned(): boolean;
  main(): boolean;
  foldable(li: ChannelRow, meta: Element, body: HTMLElement, text: unknown, id: string, also: string[]): unknown;
  tapRow(li: HTMLElement, fold: unknown): void;
  sayRowShortcut(el: Element, name: string): void;
  openReply(messages: Message[], li: HTMLElement, quote: unknown): void;
  takeQuote(button: Element): unknown;
  draftMarker(messages: Message[], li: HTMLElement): Node;
  replyingTo(message: Message): boolean;
  markReplying(li: HTMLElement, on: boolean): void;
  addThreadDecoration(acts: HTMLElement, message: Message, li: HTMLElement, way: boolean): void;
  upstreamReadMark(): boolean;
  scheduleBackSync(): void;
  guardQuietly<T>(fn: () => T): (...args: unknown[]) => Promise<unknown>;
  markReadUpstream(id: string): Promise<unknown>;
  /** Capture the credential an act belongs to (`#3469` fold); required. */
  captureCredential(): () => boolean;
  storedSlackOpen(): string;
  isPinnedId(id: unknown): boolean;
  togglePin(messages: Message[]): Promise<unknown>;
  toggleBookmarkAt(li: HTMLElement): void;
  copyDeepLink(message: Message): Promise<unknown>;
  toggleArchived(ids: string[], li: HTMLElement): Promise<unknown>;
  markNotNoise(ids: string[]): Promise<unknown>;
  swipeable(li: HTMLElement, messages: Message[]): void;
  searchable(li: HTMLElement, ...parts: unknown[]): void;
  anchorsIn(body: HTMLElement): Array<{ href: string }>;
  drawLinkedOn(li: HTMLElement, ids: string[]): void;
  idsOf(row: Element): string[];
  archived(): Set<string>;
  onTheirWay(): string[];
  flashDone(row: HTMLElement): void;
  unflashDone(row: HTMLElement): void;
  dismissMessages(body: { messages: string[] }, bump: unknown): Promise<unknown>;
  throughBump(row: HTMLElement): unknown;
  doneSaved(ids: string[], holds: () => boolean): Promise<boolean>;
  doneHeldHere(ids: string[]): boolean;
  selectedChannelId(): string;
  setStatus(text: string): void;
  currentChannelId(): string | null;
  channels(): Array<{ id?: unknown; provider?: unknown }>;
  providers(): { has(key: string): boolean; size: number };
  serviceLabel(key: string): string;
  providerOfChannel(id: unknown): { name?: unknown } | null;
  chatServiceName(): string;
  copyRefused: string;
  replyButtonTitle: string;
  historyReach(): { start: boolean; topLevel: boolean; whole: boolean; threads: number; full: number };
  closeOpenMenu(name: string): boolean;
  /** `#1825`: a label chip was clicked: open the search filtered to that label. */
  /** Open the search filtered to one label NAME (`#kvm`, `merge queue`; `#2279`). */
  filterToLabel(label: string, row: HTMLElement): void;
  /** Open the label picker for the row's messages (`#2279`), under `anchor`. */
  openLabelPicker(messages: Message[], row: HTMLElement, anchor: HTMLElement): void;
  /** `#2863 vibe-talk-message-pop-out`: draw the row's messages into a window of their own. */
  openPopout(messages: Message[]): void;
}

/** The row drawer's commands and questions. */
export interface ChannelRows {
  readonly rowMenus: RowMenus;
  emptyMessage(message: Message | null | undefined): boolean;
  mayLeadToReplies(message: Message): boolean;
  hiddenEmpty(message: Message): boolean;
  glom(messages: Message[]): Message[][];
  regroupChannelRows(rebuild?: boolean, change?: (message: Message) => Message): void;
  channelRowFrame(messages: Message[]): { li: ChannelRow; meta: HTMLElement; body: HTMLElement; content: string; text: string; reactions: HTMLElement | null };
  editedMark(messages: Message[]): HTMLElement | null;
  reactionStrip(messages: Message[]): HTMLElement | null;
  discordNode(messages: Message[]): ChannelRow;
  closeRowMenuOutside(event: { target?: unknown } | null): void;
  closeRowMenuOnEscape(event: { key?: string } | null): boolean;
  markReadThroughHere(row: HTMLElement, upstreamId: string): Promise<void>;
  storedSlackOpen(): string;
  upstreamServiceName(message: Message | null): string;
  copyUpstreamLink(url: unknown, service: string): Promise<boolean>;
  copyMessageText(text: unknown): Promise<boolean>;
  writeClipboardText(value: string): Promise<boolean>;
  channelSummary(count: number, complete: unknown, label: string): string;
  /** Draw the channel's rows as they now stand, held by the scroll owner where it holds rows. */
  renderChannelRows(): void;
  /** The render pass itself, where a caller is already holding the rows. */
  renderChannelRowsNow(): void;
  /** `#1990 vibe-talk-archive-single-row-dress`: dress only the rows an archive changed. */
  dressDoneRows(ids: readonly string[]): void;
}

/** No menu open, nothing drawn. */
export function createChannelRows(deps: ChannelRowsDependencies): ChannelRows {
  const el = deps.byId;
  // `#2276`: the debug mode's hooks, or the plain call where the page wires none.
  const span = <T>(name: string, fn: () => T): T => (deps.debugSpan ? deps.debugSpan(name, fn) : fn());

  // `#1836`: rows first measured while their list is hidden have no layout
  // yet; when a list gains size, measure what stands in it. Placement follows
  // WIDTH changes only: a height change (the keyboard) never re-measures.
  if (typeof ResizeObserver !== "undefined") {
    const widths = new Map<Element, number>();
    const watcher = new ResizeObserver((entries) => {
      for (const entry of entries) {
        const width = entry.contentRect.width;
        if (width <= 0 || widths.get(entry.target) === width) continue;
        widths.set(entry.target, width);
        for (const row of entry.target.children) measureLabelRow(row as HTMLElement);
      }
    });
    for (const listId of ["discord-log", "pinned-log"]) {
      try {
        watcher.observe(el(listId));
      } catch { /* a list this page has not drawn */ }
    }
  }

  function emptyMessage(message: Message | null | undefined): boolean {
    if (!message || !BLANK_TEXT.test(String(message.content || ""))) return false;
    if (Array.isArray(message.reactions) && message.reactions.some((reaction) => reaction && (reaction as { count?: number }).count as number > 0)) return false;
    return !mayLeadToReplies(message);
  }

  function mayLeadToReplies(message: Message): boolean {
    const thread = message.thread as { is_root?: boolean; reply_count?: number; root_message_id?: unknown } | null | undefined;
    if (thread && thread.is_root === true && thread.reply_count !== 0) return true;
    const id = String(message.id);
    const own = thread && thread.is_root === true ? deps.threadOf(message) : null;
    return deps.heldThreads().some((summary) => summary && summary.root && String(summary.root.id) === id &&
        summary.reply_count !== 0) ||
      deps.heldMessages().some((held) => {
        const heldThread = held.thread as { is_root?: boolean; root_message_id?: unknown } | null | undefined;
        return heldThread && heldThread.is_root !== true &&
          (String(heldThread.root_message_id) === id || (own !== null && deps.threadOf(held) === own));
      });
  }

  function hiddenEmpty(message: Message): boolean {
    // `#3469`: a blank envelope is still the record the reader asked to
    // see. The server already clears its layout blank bit, but blankness
    // is worked out again here from the words, so the stamp is asked here
    // too — Hide empty shouldn't make shown infrastructure vanish.
    return !isSystemMessage(message) && deps.hideEmptyOn() && emptyMessage(message);
  }

  function glom(messages: Message[]): Message[][] {
    const groups: Message[][] = [];
    for (const message of messages) {
      if (hiddenEmpty(message)) continue;
      const last = groups[groups.length - 1];
      if (last && joinsGroup(last[last.length - 1] as Message, message, deps.combineOn(), deps.archived())) {
        last.push(message);
      } else {
        groups.push([message]);
      }
    }
    return groups;
  }

  function regroupChannelRows(rebuild = false, change?: (message: Message) => Message): void {
    const list = el("discord-log");
    // `#2279`: `change` gives held messages their new copies (a label added after the fact on a
    // flat provider, whose rows are its store); a changed copy's row is drawn again, in place.
    const listed = deps.listedMessages();
    const messages = change ? listed.map((message) => change(message as Message)) : listed;
    deps.preservingScroll(() => {
      // `rebuild`: every row is built again, as when the links switch rewires each body as it
      // is built (`#543`); a kept row would keep what the old switch gave it.
      patchRows(list, glom(messages), (group) => discordNode(group), [],
        rebuild ? () => false : (drawn, incoming) => drawn === incoming);
      renderChannelRows();
    }, "other");
    deps.renderScrollTools();
  }

  function channelRowFrame(messages: Message[]): { li: ChannelRow; meta: HTMLElement; body: HTMLElement; content: string; text: string; reactions: HTMLElement | null } {
    const message = messages[0] as Message;
    const li = document.createElement("li") as ChannelRow;
    li.className = "discord-message";
    li.setAttribute("data-id", String(message.id));
    li.setAttribute("data-ids", messages.map((m) => String(m.id)).join(" "));
    li.messages = messages;
    if ((message as { reply_to?: unknown }).reply_to) {
      li.setAttribute("data-reply-to", String((message as { reply_to?: unknown }).reply_to));
    }
    li.setAttribute(
      "data-answers",
      messages
        .map((m) => ((m as { reply_to?: unknown }).reply_to ? String((m as { reply_to?: unknown }).reply_to) : ""))
        .filter(Boolean)
        .join(" ")
    );
    li.setAttribute("data-author-id", String((message as { author_id?: unknown }).author_id || ""));
    li.setAttribute("data-author", String(message.author || ""));
    li.setAttribute("data-author-bot", (message as { author_is_bot?: unknown }).author_is_bot ? "true" : "false");
    const meta = document.createElement("div");
    meta.className = "meta";
    if ((message as { reply_to?: unknown }).reply_to) {
      const said = document.createElement("span");
      said.className = "reply-said sr-only";
      said.textContent = "reply. ";
      meta.append(said);
    }
    const author = document.createElement("span");
    author.textContent = (message as { author_is_bot?: unknown }).author_is_bot ? `${message.author} (bot)` : String(message.author);
    const timeLabel = messageTimeLabel(message);
    const timeSaid = shortLocalTime(message);
    const stamp = timeNode("msg-time", messageDate(message), timeLabel, timeSaid);
    author.className = "msg-author";
    const pinChip = document.createElement("span");
    pinChip.className = "pin-chip";
    pinChip.hidden = true;
    pinChip.textContent = "Pinned";
    const edited = editedMark(messages);
    // `#3469`: System beside Pinned, before the labels. Hidden until the
    // dress says so, as Pinned is.
    meta.append(author, stamp, ...(edited ? [edited] : []), systemChip(), pinChip);
    // `#1825 vibe-talk-hashtag-labels`: the row's labels as chips in the meta
    // line, styled like Pinned (gold stays Pinned-only). The labels are the
    // server's derivation, served with the message; clicking one filters.
    const rowLabels: string[] = [];
    // `#2279 vibe-talk-post-facto-labels`: the plain labels added from the menu ride
    // beside the hashtag ones, by name (no `#`); one chip per name across the row.
    const rowPlain: string[] = [];
    for (const message of messages) {
      for (const label of (message as { labels?: string[] }).labels || []) {
        if (!rowLabels.includes(label)) rowLabels.push(label);
      }
      for (const label of (message as { plain_labels?: string[] }).plain_labels || []) {
        if (!rowPlain.includes(label)) rowPlain.push(label);
      }
    }
    const labelCluster = document.createElement("span");
    labelCluster.className = "label-chips";
    for (const name of [...rowLabels.map((slug) => `#${slug}`), ...rowPlain]) {
      const chip = document.createElement("button");
      chip.type = "button";
      chip.className = name.startsWith("#") ? "label-chip" : "label-chip label-chip-plain";
      chip.textContent = name;
      chip.title = `Show only ${name}`;
      chip.setAttribute("aria-label", `Filter to label ${name}`);
      chip.addEventListener("click", (event) => {
        event.stopPropagation();
        deps.filterToLabel(name, li);
      });
      labelCluster.append(chip);
    }
    if (rowLabels.length + rowPlain.length > 0) meta.append(labelCluster);
    const body = document.createElement("div");
    body.className = "body";
    deps.renderBodyInto(body, messages);
    // Owner thread 168, completed by `#1836 label-inline-fallback`: a body
    // line of ONLY hashtags is the labels said twice once the chips stand in
    // the header, so it hides at render time (the stored text, raw view and
    // copy keep it whole) — but only while the header has room, which
    // `measureLabelRow` decides per row after layout: one visual label row
    // in the cluster, or the labels stay inline and the line stands.
    if (rowLabels.length > 0) hideHashtagOnlyLines(body, rowLabels);
    const heading = deps.headingOf(message);
    const firstBody = body.children[0];
    if (heading && firstBody && deps.restatedMarked(firstBody)) {
      firstBody.setAttribute("data-rh", "");
      // `#3237`: the promotion estimate must count what else shares the line.
      // It predates the slug badge (`#1819`), so a long slug spilled a heading
      // the estimate swore would fit; labels are the same kind of neighbour.
      const slug = (message as { thread?: { display_name?: unknown } | null }).thread?.display_name;
      const neighbours = (typeof slug === "string" ? [...slug].length + 8 : 0)
        + [...rowLabels, ...rowPlain].reduce((sum, name) => sum + [...name].length + 3, 0);
      li.setAttribute("data-rh-len", deps.headingLength(heading, [...timeLabel].length - [...timeSaid].length + neighbours));
      meta.append(deps.headingPieces(heading));
    }
    li.append(meta, body);
    const text = renderedText(body);
    const reactions = reactionStrip(messages);
    if (reactions) li.append(reactions);
    return { li, meta, body, content: combinedContent(messages), text, reactions };
  }

  /**
   * Place one row's labels (`#1836`, approved design): the header chips stand
   * only when they occupy ONE visual row in their cluster; otherwise the
   * cluster hides and the hashtag lines stand inline in the body. Measured
   * from layout (chip offsetTops), called by the render pass after a row is
   * laid out and again on width changes — never on height changes, so the
   * on-screen keyboard cannot flip a row. A live edit rebuilds the row, and
   * the next pass measures the new labels again.
   */
  function measureLabelRow(row: HTMLElement): void {
    // A row a test double drew without the full element surface has no
    // layout to measure; placement waits for a real row.
    if (typeof row.querySelector !== "function") return;
    const cluster = row.querySelector(".label-chips") as HTMLElement | null;
    if (!cluster || cluster.children.length === 0) return;
    const wasHidden = cluster.hidden;
    if (wasHidden) cluster.hidden = false;
    // `#2279` (liaison, owner rule 370): the chips never push the row's controls (⋯) off the
    // header line, leaving an empty band. Measured with the chips inline: where the controls
    // wrapped below the author, the chips take a line of their own under the header instead
    // (`data-labels-below`, 09-to-do-view.css), and the controls stand on the first line.
    row.removeAttribute("data-labels-below");
    const author = row.querySelector(".msg-author") as HTMLElement | null;
    const controls = row.querySelector(".row-acts") as HTMLElement | null;
    if (author && controls && controls.offsetTop > author.offsetTop + 1) row.setAttribute("data-labels-below", "");
    const tops = new Set([...cluster.children].map((chip) => (chip as HTMLElement).offsetTop));
    const room = tops.size <= 1;
    cluster.hidden = !room;
    for (const line of row.querySelectorAll(".hashtag-line")) {
      (line as HTMLElement).hidden = room;
    }
    void wasHidden;
  }

  /** Hide each body line whose whole text is hashtags the header chips name (`#1825`). */
  function hideHashtagOnlyLines(body: HTMLElement, labels: string[]): void {
    const onlyHashtags = (text: string): boolean => {
      const tokens = text.trim().split(/\s+/).filter(Boolean);
      return tokens.length > 0 && tokens.every((token) => {
        const match = /^#([A-Za-z][A-Za-z0-9_-]*)$/.exec(token);
        return match !== null && labels.includes(match[1]!.toLowerCase());
      });
    };
    const visit = (block: Element): void => {
      if (onlyHashtags(block.textContent || "")) {
        (block as HTMLElement).hidden = true;
        block.classList.add("hashtag-line");
        return;
      }
      // A hashtag-only line inside a block: lines split by <br> or by a
      // newline inside a text node. Hide that line's pieces and its break,
      // leaving the rest of the block standing.
      type Piece = { node: Node; text: string };
      const segments: Piece[][] = [[]];
      for (const node of [...block.childNodes]) {
        if (node.nodeName === "BR") {
          segments.push([]);
        } else if (node.nodeType === 3) {
          (node.textContent || "").split("\n").forEach((part, at) => {
            if (at > 0) segments.push([]);
            if (part) segments[segments.length - 1]!.push({ node, text: part });
          });
        } else {
          segments[segments.length - 1]!.push({ node, text: node.textContent || "" });
        }
      }
      if (segments.length < 2) {
        // Not a line container itself (a wrapper, say): look inside.
        for (const child of [...block.children]) visit(child);
        return;
      }
      for (const segment of segments) {
        if (!onlyHashtags(segment.map((piece) => piece.text).join(" "))) continue;
        const nodes = [...new Set(segment.map((piece) => piece.node))];
        for (const node of nodes) {
          if (node instanceof HTMLElement) {
            node.hidden = true;
            node.classList.add("hashtag-line");
          } else if (node.parentNode) {
            // A text node holding more than this line keeps its other lines:
            // rebuild it as line spans, this one hidden.
            const parent = node.parentNode;
            const lines = (node.textContent || "").split("\n");
            for (const [at, line] of lines.entries()) {
              if (at > 0) parent.insertBefore(document.createElement("br"), node);
              const span = document.createElement("span");
              span.textContent = line;
              if (onlyHashtags(line)) {
                span.hidden = true;
                span.className = "hashtag-line";
              }
              parent.insertBefore(span, node);
            }
            parent.removeChild(node);
            break;
          }
        }
      }
    };
    for (const block of [...body.children]) visit(block);
  }

  function editedMark(messages: Message[]): HTMLElement | null {
    const edited = rowEdited(messages) as { at: Date | null } | null;
    if (edited === null) return null;
    const mark = document.createElement(edited.at === null ? "span" : "time");
    mark.className = EDITED_MARK;
    mark.textContent = "(edited)";
    if (edited.at !== null) {
      mark.setAttribute("datetime", edited.at.toISOString());
      mark.setAttribute("title", editedTitle(edited.at));
    } else {
      mark.setAttribute("title", "Edited");
    }
    return mark;
  }

  function reactionStrip(messages: Message[]): HTMLElement | null {
    const tallies = rowReactions(messages) as Array<{ custom?: boolean; own?: boolean; count: number }>;
    if (tallies.length === 0) return null;
    const strip = document.createElement("div");
    strip.className = "reactions";
    strip.setAttribute("role", "group");
    strip.setAttribute("aria-label", "Reactions");
    for (const tally of tallies) {
      const chip = document.createElement("span");
      chip.className = ["reaction", tally.custom ? "reaction-custom" : "", tally.own ? "reaction-own" : ""]
        .filter(Boolean).join(" ");
      const emoji = document.createElement("span");
      emoji.className = "reaction-emoji";
      emoji.textContent = reactionText(tally as never);
      const count = document.createElement("span");
      count.className = "reaction-count";
      count.textContent = String(tally.count);
      chip.append(emoji, count);
      if (tally.own) {
        chip.title = "You reacted";
        const mine = document.createElement("span");
        mine.className = "sr-only";
        mine.textContent = "including you";
        chip.append(mine);
      }
      strip.append(chip);
    }
    return strip;
  }

  /**
   * `#1063 collapsed-card-reaction-overlay`. The most chips a collapsed card's strip may hold and
   * still be tried on its elision line: past this the strip keeps its own row at draw time, before
   * any measuring. A custom emoji's chip (its `:name:` as text) is never tried either: its width
   * is the name's, and names run long.
   */
  const REACTION_OVERLAY_MAX_CHIPS = 4;

  /** The clear room, in CSS pixels, the overlay keeps between the elision note and the chips. */
  const REACTION_OVERLAY_GAP_PX = 8;

  /**
   * Whether `strip` may be tried overlaid at all: few enough chips, and none of them a custom
   * emoji's. The measured pass below has the last word; this only keeps a strip that cannot
   * plausibly share one line from ever being drawn over text, even for a frame.
   */
  /** Whether `element` wears the class `word` (the page's elements are read by `className`). */
  const wears = (element: Element, word: string): boolean => classWords(element).includes(word);

  function reactionOverlayCandidate(strip: HTMLElement): boolean {
    const chips = [...strip.children];
    return chips.length >= 1 && chips.length <= REACTION_OVERLAY_MAX_CHIPS &&
      !chips.some((chip) => wears(chip, "reaction-custom"));
  }

  /** The one watcher for every overlaid strip's row, made where the browser has one to give. */
  let reactionOverlayWatch: ResizeObserver | null = null;

  /**
   * `#1063 collapsed-card-reaction-overlay`. Measure an overlaid strip against what it shares
   * the card's foot with, and put it back on its own row — by taking `reactions-overlay` off it,
   * which is all the separate row ever was — if it covers anything: the elision note (with
   * `REACTION_OVERLAY_GAP_PX` to spare), the clamped text's last drawn line (the words
   * themselves, read with a range, since the body's box is the whole width however short that
   * line falls), or any other drawn block under the text (a summary line, a reply count, a
   * search excerpt). Only ever takes the overlay away, never gives it, so a row cannot flicker
   * between the two: a redraw decides again. No layout to read (no width yet, or no layout
   * engine behind the page) is no evidence either way, and settles nothing.
   *
   * The strip is first pinned with its top on the elision line's top, replacing the stylesheet's
   * foot-of-the-card anchor: the chips are a few pixels taller than that line, and what does not
   * fit in it belongs in the card's bottom padding below, never over the clamped text above. The
   * pin is redone at every measuring, so a width or fold change that moves the line moves it.
   */
  function settleReactionOverlay(li: ChannelRow, strip: HTMLElement, elided: HTMLElement, compensate = false): void {
    if (!wears(strip, "reactions-overlay")) return;
    if (li.getAttribute("data-collapsed") !== "true" || elided.hidden) return;
    strip.style.top = `${elided.offsetTop}px`;
    strip.style.bottom = "auto";
    const row = li.getBoundingClientRect();
    const drawn = strip.getBoundingClientRect();
    if (row.width < 1 || drawn.width < 1 || drawn.height < 1) return;
    const covers = (box: DOMRect, spare = 0): boolean =>
      Math.min(drawn.right, box.right) - Math.max(drawn.left - spare, box.left) > 0.5 &&
      Math.min(drawn.bottom, box.bottom) - Math.max(drawn.top, box.top) > 0.5;
    let covered = drawn.left < row.left - 0.5 || drawn.right > row.right + 0.5;
    const note = [...elided.children].find((span) => span.getBoundingClientRect().width > 0);
    if (!note) covered = true;
    else if (covers(note.getBoundingClientRect(), REACTION_OVERLAY_GAP_PX)) covered = true;
    if (!covered) {
      for (const block of li.children) {
        if (block === strip || block === elided || wears(block, "meta")) continue;
        if (!block.getClientRects().length) continue;
        if (wears(block, "body")) {
          if (typeof document.createRange !== "function") continue;
          const bodyBox = block.getBoundingClientRect();
          const range = document.createRange();
          range.selectNodeContents(block);
          // The clamp's hidden lines still have boxes, below the body's own: only a line the
          // reader can see, ending under the chips, is covered text.
          covered = [...range.getClientRects()].some((line) => line.top < bodyBox.bottom - 0.5 && covers(line));
        } else {
          covered = covers(block.getBoundingClientRect());
        }
        if (covered) break;
      }
    }
    if (covered) {
      // A later un-overlay (a width or fold change, through the watcher below) grows the
      // card after paint: the growth goes through the owner's hold, so the reader the
      // growth would have shifted is put back (`#1251 scroll-single-owner`). Only in
      // Main's scroller: the side column's growth shifts no reader of this list.
      const unoverlay = (): void => {
        setClassWord(strip, "reactions-overlay", false);
        strip.style.top = "";
        strip.style.bottom = "";
        if (reactionOverlayWatch) reactionOverlayWatch.unobserve(li);
      };
      if (compensate && li.closest("#side-scroll") === null) deps.preservingScroll(unoverlay);
      else unoverlay();
    }
  }

  /**
   * Put a collapsed card's strip on its elision line (`#1063 collapsed-card-reaction-overlay`):
   * mark it for the stylesheet, then, once the row is on the page and whenever its width
   * changes, let `settleReactionOverlay` measure it. A browser with no frames settles nothing
   * and keeps the overlay only where the stylesheet's own guards allow it.
   */
  /**
   * Overlays drawn in a batch, settled together before the first paint (`#1251
   * scroll-single-owner`, decide-before-paint): a row is built detached, so the
   * decision waits for the task that puts it on the page — one shared microtask,
   * never one layout per row. A row still off the page keeps the frame-later path.
   */
  let overlayBatch: Array<{ li: ChannelRow; strip: HTMLElement; elided: HTMLElement }> = [];
  let overlayBatchScheduled = false;

  function queueOverlaySettle(li: ChannelRow, strip: HTMLElement, elided: HTMLElement): void {
    overlayBatch.push({ li, strip, elided });
    if (overlayBatchScheduled || typeof queueMicrotask !== "function") return;
    overlayBatchScheduled = true;
    queueMicrotask(() => {
      overlayBatchScheduled = false;
      const batch = overlayBatch;
      overlayBatch = [];
      for (const one of batch) {
        if (one.li.isConnected) settleReactionOverlay(one.li, one.strip, one.elided);
      }
    });
  }

  function overlayReactions(li: ChannelRow, strip: HTMLElement, elided: HTMLElement): void {
    setClassWord(strip, "reactions-overlay", true);
    queueOverlaySettle(li, strip, elided);
    if (typeof requestAnimationFrame === "function") {
      requestAnimationFrame(() => settleReactionOverlay(li, strip, elided));
    }
    if (typeof ResizeObserver === "function") {
      if (!reactionOverlayWatch) {
        reactionOverlayWatch = new ResizeObserver((seen) => {
          for (const { target } of seen) {
            const row = target as ChannelRow;
            const held = [...row.children].find((kid) => wears(kid, "reactions-overlay")) as HTMLElement | undefined;
            const line = [...row.children].find((kid) => wears(kid, "elided")) as HTMLElement | undefined;
            if (held && line) settleReactionOverlay(row, held, line, true);
            else if (reactionOverlayWatch) reactionOverlayWatch.unobserve(row);
          }
        });
      }
      reactionOverlayWatch.observe(li);
    }
  }

  const rowMenus: RowMenus = createRowMenus();

  function discordNode(messages: Message[]): ChannelRow {
    const message = messages[0] as Message;
    const { li, meta, body, content, text, reactions } = channelRowFrame(messages);
    if ((message as { reply_to?: unknown }).reply_to && !deps.pinned() && !deps.main()) li.replaceChildren(deps.replyArrow(li), ...li.children);
    const fold = deps.foldable(li, meta, body, text, String(message.id), messages.slice(1).map((m) => String(m.id)));
    deps.tapRow(li, fold);
    if (fold) deps.sayRowShortcut(fold as Element, "fold");
    if (reactions) li.append(reactions);
    // `#1063 collapsed-card-reaction-overlay`: a folded card is laid out as if it had no
    // reactions, and a small strip goes over its elision line instead of taking a line of its
    // own. The fold's entry holds that line; with no line to share, the strip keeps its row.
    const elided = (li.foldEntry as { elided?: HTMLElement | null } | undefined)?.elided;
    if (fold && reactions && elided && reactionOverlayCandidate(reactions)) {
      overlayReactions(li, reactions, elided);
    }
    const reply = document.createElement("button");
    reply.className = "reply-button";
    reply.setAttribute("type", "button");
    reply.setAttribute("title", deps.replyButtonTitle);
    reply.textContent = "Reply";
    reply.addEventListener("click", deps.inThisColumn(() => deps.openReply(messages, li, deps.takeQuote(reply))));
    deps.sayRowShortcut(reply, "reply-button");
    const acts = document.createElement("span");
    acts.className = "row-acts";
    meta.append(acts);
    acts.append(deps.draftMarker(messages, li), reply);
    if (deps.replyingTo(messages[0] as Message)) deps.markReplying(li, true);
    li.replyButton = reply;
    deps.addThreadDecoration(acts, message, li, deps.pinned() || deps.main());
    const upstreamRead = document.createElement("button");
    upstreamRead.className = "upstream-read-button";
    upstreamRead.setAttribute("type", "button");
    // `#3471`: this message's channel's service, as its Open-in link names it — never
    // the deployment-wide list, which names every service the server reads.
    const service = upstreamServiceName(message);
    upstreamRead.setAttribute(
      "title",
      `Move ${service}'s own read marker for the whole space to this message, so ${service} shows ` +
        "it and everything before it as read. This app's Done is separate."
    );
    upstreamRead.textContent = `In ${service} only · whole space`;
    upstreamRead.setAttribute("aria-label", `Mark read in ${service} only · whole space`);
    upstreamRead.hidden = !deps.upstreamReadMark();
    const upstreamBoundary = messages[messages.length - 1] as Message;
    const more = document.createElement("span");
    more.className = "row-more";
    const moreButton = document.createElement("button");
    moreButton.className = "row-more-button";
    moreButton.setAttribute("type", "button");
    moreButton.setAttribute("aria-label", "More options for this message");
    moreButton.setAttribute("aria-expanded", "false");
    moreButton.setAttribute("title", "More options");
    moreButton.textContent = "⋯";
    const menu = document.createElement("span");
    menu.className = "row-more-menu";
    menu.hidden = true;
    // `#1228 menu-above-chips`. While open the menu renders in the top layer, above the floating
    // chips, the read strip, the freshness pill and the composer. Inside the list it could never
    // get there: the scroller is one stacking context (contain and mask in the stylesheet) and a
    // read row is another (opacity and filter), so a z-index on the menu competed only inside its
    // row. The top layer has no such parent. Where it is unavailable the menu stays in the list on
    // the overlay scale's menu layer (09-to-do-view.css) — still above the chips wherever the two
    // stacking contexts meet, and the closed menu's place either way.
    menu.setAttribute("popover", "manual");
    type TopLayerMenu = HTMLElement & {
      showPopover?: () => void;
      hidePopover?: () => void;
      matches?: (selector: string) => boolean;
    };
    const topMenu = menu as TopLayerMenu;
    const topLayerOpen = (): boolean => {
      try {
        return typeof topMenu.matches === "function" && topMenu.matches(":popover-open");
      } catch {
        return false;
      }
    };
    // Place the top-layer menu from its row: right-aligned to the row, under its meta line, flipped
    // above the line where below would leave the viewport. Viewport coordinates, because the top
    // layer is fixed; nothing is placed where the row has no layout (the page suite's fake DOM),
    // which reads only the hidden state.
    const placeTopMenu = (): void => {
      if (typeof window === "undefined" || typeof menu.getBoundingClientRect !== "function") return;
      const rowBox = li.getBoundingClientRect();
      const metaBox = meta.getBoundingClientRect();
      const menuBox = menu.getBoundingClientRect();
      if (!rowBox.width || !menuBox.height) return;
      const viewWidth = document.documentElement.clientWidth;
      const viewHeight = document.documentElement.clientHeight;
      const gap = 4;
      const edge = 8;
      const width = Math.min(menuBox.width || rowBox.width, Math.max(0, viewWidth - edge * 2));
      let left = rowBox.right - (width || menuBox.width);
      left = Math.min(Math.max(left, edge), Math.max(edge, viewWidth - (width || menuBox.width) - edge));
      let top = metaBox.bottom + gap;
      if (top + menuBox.height > viewHeight - edge && metaBox.top - menuBox.height - gap >= edge) {
        top = metaBox.top - menuBox.height - gap;
      }
      top = Math.min(Math.max(top, edge), Math.max(edge, viewHeight - menuBox.height - edge));
      menu.style.left = `${left}px`;
      menu.style.top = `${top}px`;
      menu.style.right = "auto";
    };
    // The top-layer menu stays where it opened while the list scrolls behind it, as a native
    // popover does; a scroll or a resize leaves it where the reader opened it, and the next
    // outside tap, Escape or Back closes it. (Following the row would move it between a tap's
    // measuring and its landing; closing on scroll would let the scroll that positioned the row
    // close the menu it opened.)
    let detachTopMenu: (() => void) | null = null;
    const watchTopMenu = (): void => {
      detachTopMenu = null;
    };
    const setMenu = (open: boolean): void => {
      if (open) {
        menu.hidden = false;
        if (typeof topMenu.showPopover === "function") {
          try {
            if (!topLayerOpen()) topMenu.showPopover();
            placeTopMenu();
            watchTopMenu();
          } catch {
            // The in-list fallback above: shown by hidden alone, on the menu layer.
          }
        }
      } else {
        detachTopMenu?.();
        if (typeof topMenu.hidePopover === "function" && topLayerOpen()) {
          try {
            topMenu.hidePopover();
          } catch {
            // Already down; hidden below is the state the page reads.
          }
        }
        menu.style.left = "";
        menu.style.top = "";
        menu.style.right = "";
        menu.hidden = true;
      }
      moreButton.setAttribute("aria-expanded", open ? "true" : "false");
      if (open) rowMenus.opened({ root: more, close: closeMenu, button: moreButton });
      else rowMenus.closed(closeMenu);
      deps.scheduleBackSync();
    };
    const closeMenu = (): void => setMenu(false);
    moreButton.addEventListener("click", deps.inThisColumn(() => setMenu(menu.hidden)));
    deps.sayRowShortcut(moreButton, "row-more-button");
    upstreamRead.addEventListener("click", deps.inThisColumn(() => {
      setMenu(false);
      deps.guardQuietly(() => deps.markReadUpstream(String(upstreamBoundary.id)))();
    }));
    const copy = document.createElement("button");
    copy.className = "row-copy-button";
    copy.setAttribute("type", "button");
    copy.setAttribute("title", "Copy this message's text to the clipboard");
    copy.textContent = "Copy text";
    deps.sayRowShortcut(copy, "row-copy-button");
    copy.addEventListener("click", deps.inThisColumn(() => {
      setMenu(false);
      deps.guardQuietly(() => copyMessageText(content))();
    }));
    const upstreamUrl = upstreamUrlOf(message as never);
    let openLink: HTMLAnchorElement | null = null;
    let copyLink: HTMLButtonElement | null = null;
    if (upstreamUrl !== null) {
      const linkService = upstreamServiceName(message);
      const appUrl = upstreamAppUrlOf(message as never);
      const opensInApp = appUrl !== null && storedSlackOpen() === "app";
      const opensAt = opensInApp ? (appUrl as string) : upstreamUrl;
      openLink = document.createElement("a");
      openLink.className = "row-open-link-button";
      openLink.setAttribute("href", opensAt);
      if (!opensInApp) {
        openLink.setAttribute("target", "_blank");
        openLink.setAttribute("rel", "noopener noreferrer");
      }
      openLink.setAttribute("title", `Open this message in ${linkService}: ${opensAt}`);
      openLink.textContent = `Open in ${linkService}`;
      deps.sayRowShortcut(openLink, "row-open-link-button");
      openLink.addEventListener("click", deps.inThisColumn(() => setMenu(false)));
      openLink.addEventListener("keydown", (event: KeyboardEvent) => {
        if (event.key === " " && !event.ctrlKey && !event.metaKey && !event.altKey) event.preventDefault();
      });
      openLink.addEventListener("keyup", deps.inThisColumn((event: KeyboardEvent) => {
        if (event.key !== " " || event.ctrlKey || event.metaKey || event.altKey) return;
        event.preventDefault();
        (openLink as HTMLAnchorElement).click();
      }));
      copyLink = document.createElement("button");
      copyLink.className = "row-copy-link-button";
      copyLink.setAttribute("type", "button");
      copyLink.setAttribute("title", `Copy this message's address in ${linkService} to the clipboard: ${upstreamUrl}`);
      copyLink.textContent = `Copy ${linkService} link`;
      deps.sayRowShortcut(copyLink, "row-copy-link-button");
      copyLink.addEventListener("click", deps.inThisColumn(() => {
        setMenu(false);
        deps.guardQuietly(() => copyUpstreamLink(upstreamUrl, linkService))();
      }));
    }
    // `#2863 vibe-talk-message-pop-out`: the message in a window of its own, beside Open in
    // <service>. Built on every row; the stylesheet alone draws it, in the desktop regime only
    // (20-desktop-regime.css), as it decides the reading column: on a phone a window is a tab.
    const popoutItem = document.createElement("button");
    popoutItem.className = "row-popout-button";
    popoutItem.setAttribute("type", "button");
    popoutItem.setAttribute(
      "title",
      "Open this message in a window of its own: its links bring their messages up here, in this window"
    );
    popoutItem.textContent = "Open in window";
    popoutItem.addEventListener("click", deps.inThisColumn(() => {
      setMenu(false);
      deps.openPopout(messages);
    }));
    const readThrough = document.createElement("button");
    readThrough.className = "row-read-through-button";
    readThrough.setAttribute("type", "button");
    readThrough.textContent = deps.upstreamReadMark() ? `Through here · also in ${service}` : "Through here";
    readThrough.setAttribute(
      "aria-label",
      deps.upstreamReadMark() ? `Mark read through here · also in ${service}` : "Mark read through here"
    );
    readThrough.setAttribute(
      "title",
      "Mark this message and every message above it in this list as Done here" +
        (deps.upstreamReadMark() ? `, and move ${service}'s own read marker for the whole space.` : ".")
    );
    deps.sayRowShortcut(readThrough, "row-read-through-button");
    readThrough.addEventListener("click", deps.inThisColumn(() => {
      setMenu(false);
      deps.guardQuietly(() => markReadThroughHere(li, String(upstreamBoundary.id)))();
    }));
    const pinItem = document.createElement("button");
    pinItem.className = "row-pin-button";
    pinItem.setAttribute("type", "button");
    pinItem.setAttribute(
      "title",
      "Pin this message on this server, for every device; find it again with the Pinned filter beside " +
        `the search glass. ${service}'s own pinned messages are not changed.`
    );
    pinItem.textContent = messages.some((m) => deps.isPinnedId(m.id)) ? "Unpin message" : "Pin message";
    deps.sayRowShortcut(pinItem, "row-pin-button");
    pinItem.addEventListener("click", deps.inThisColumn(() => {
      setMenu(false);
      deps.guardQuietly(() => deps.togglePin(messages))();
    }));
    // `#2279 vibe-talk-post-facto-labels`: label the message after the fact, with the
    // same labels a typed hashtag makes, from the menu that pins it.
    const labelItem = document.createElement("button");
    labelItem.className = "row-label-button";
    labelItem.setAttribute("type", "button");
    labelItem.setAttribute(
      "title",
      "Add a label to this message on this server, for every device: a #hashtag label or a plain " +
        `one. Find it again in the Labels drop-down. ${service} is not changed.`
    );
    labelItem.textContent = "Add label…";
    deps.sayRowShortcut(labelItem, "row-label-button");
    labelItem.addEventListener("click", deps.inThisColumn(() => {
      setMenu(false);
      deps.openLabelPicker(messages, li, moreButton);
    }));
    const bookmarkItem = document.createElement("button");
    bookmarkItem.className = "row-bookmark-button";
    bookmarkItem.setAttribute("type", "button");
    bookmarkItem.setAttribute(
      "title",
      "Your place in this channel, kept on this server for every device: a line above this message. " +
        "Nothing is marked Done."
    );
    bookmarkItem.textContent = "Bookmark above";
    deps.sayRowShortcut(bookmarkItem, "row-bookmark-button");
    bookmarkItem.addEventListener("click", deps.inThisColumn(() => {
      setMenu(false);
      deps.toggleBookmarkAt(li);
    }));
    const readGroup = document.createElement("span");
    readGroup.className = "row-more-group";
    readGroup.setAttribute("role", "group");
    readGroup.setAttribute("aria-label", "Mark read");
    const readCaption = document.createElement("span");
    readCaption.className = "row-more-caption";
    readCaption.setAttribute("aria-hidden", "true");
    readCaption.textContent = "Mark read";
    readGroup.append(readCaption, readThrough, upstreamRead);
    const deepCopy = document.createElement("button");
    deepCopy.className = "row-copy-deep-link-button";
    deepCopy.setAttribute("type", "button");
    deepCopy.setAttribute("title", "Copy a link that opens this app on this message");
    deepCopy.textContent = "Copy vibe-talk link";
    deps.sayRowShortcut(deepCopy, "row-copy-deep-link-button");
    deepCopy.addEventListener("click", deps.inThisColumn(() => {
      setMenu(false);
      deps.guardQuietly(() => deps.copyDeepLink(message))();
    }));
    menu.append(copy, ...(openLink ? [openLink] : []), popoutItem, ...(copyLink ? [copyLink] : []), deepCopy, pinItem, labelItem, bookmarkItem, readGroup);
    more.append(moreButton, menu);
    acts.append(more);
    const done = document.createElement("button");
    done.className = "done-button";
    done.setAttribute("type", "button");
    done.setAttribute("title", "Mark as dealt with here. This does not change the source chat service.");
    done.textContent = "Done";
    const ids = messages.map((m) => String(m.id));
    done.addEventListener("click", deps.inThisColumn(() => deps.guardQuietly(() => deps.toggleArchived(ids, li))()));
    deps.sayRowShortcut(done, "done-button");
    const rescue = document.createElement("button");
    rescue.className = "not-noise-button";
    rescue.setAttribute("type", "button");
    rescue.setAttribute("title", "This is a real message. Stop reading it automatically; the rule stays as it is.");
    rescue.textContent = "Not noise";
    rescue.hidden = !messages.every((m) => isNoise(m as never));
    rescue.addEventListener("click", deps.inThisColumn(() => deps.guardQuietly(() => deps.markNotNoise(ids))()));
    acts.append(rescue, done);
    // `#3469` review: marked where the row is built, not only where a dress
    // pass reaches it. A same-channel far search hit is this same card
    // placed among the loaded rows, and the render pass deliberately never
    // dresses a placed hit (`#2422`), so waiting for that pass left a weekly
    // card with no chip, a visible Done, and no `data-system` for the keys,
    // the sweep or Shift+E to read. The dress still revisits a kept row, so
    // a classification that moves doesn't leave this first answer standing.
    // Every constituent, as the dress judges it: a mixed row's ordinary half
    // still wants its Done.
    const systemRow = messages.length > 0 && messages.every(isSystemMessage);
    dressSystemMark(li, systemRow ? systemKind(messages[0]) : null);
    if (systemRow) {
      done.hidden = true;
      rescue.hidden = true;
    }
    deps.swipeable(li, messages);
    deps.searchable(li, message.author, text, ...deps.anchorsIn(body).map((link) => link.href));
    deps.drawLinkedOn(li, messages.map((one) => String(one.id)));
    return li;
  }

  function closeRowMenuOutside(event: { target?: unknown } | null): void {
    const menu = rowMenus.open() as { root: Node; close(): void } | null;
    if (menu && !nodeWithin(menu.root as never, event && event.target as never)) menu.close();
  }

  function closeRowMenuOnEscape(event: { key?: string } | null): boolean {
    if (!event || event.key !== "Escape") return false;
    return deps.closeOpenMenu("menu:row");
  }

  async function markReadThroughHere(row: HTMLElement, upstreamId: string): Promise<void> {
    const stands = deps.captureCredential();
    if (!stands()) return;
    const thread = row.getAttribute("data-unpack-thread");
    const main = row.hasAttribute("data-main-row");
    const rows = [...((row.parentNode || el("discord-log")) as HTMLElement).children]
      .filter((one) => (main ? one.hasAttribute("data-main-row") : thread === null || one.getAttribute("data-unpack-thread") === thread));
    const at = rows.indexOf(row);
    if (at < 0) return;
    // `#3469`: infrastructure in the stretch, the boundary itself included,
    // isn't covered. The act still works with a system row as its boundary —
    // the server's bankruptcy accepts one and skips the system ids — but the
    // covered set, the count this says and what it waits for all have to
    // leave them out, or `doneHeldHere` answers false for a Done nobody
    // could make and the upstream half is refused with a confusing message.
    const systemIds = new Set(rows.slice(0, at + 1)
      .flatMap((one) => rowMessages(one)).filter(isSystemMessage).map((message) => String(message.id)));
    const covered = rows.slice(0, at + 1).flatMap((one) => deps.idsOf(one))
      .filter((id) => !systemIds.has(id));
    const ids = covered.filter((id) => !deps.archived().has(id));
    const channel = String(deps.selectedChannelId());
    const onTheirWay = [...deps.onTheirWay()];
    const waitingFor = [...new Set([...covered, ...onTheirWay.filter((id) => !systemIds.has(id))])];
    if (ids.length) {
      deps.flashDone(row);
      try {
        await deps.dismissMessages({ messages: ids }, deps.throughBump(row));
      } catch (error) {
        deps.unflashDone(row);
        throw error;
      }
    }
    let upstream = false;
    const service = upstreamServiceName({ channel_id: channel } as Message);
    const count = `${ids.length} message${ids.length === 1 ? "" : "s"}`;
    if (deps.upstreamReadMark() && upstreamId) {
      if (!(await deps.doneSaved(waitingFor, () => String(deps.selectedChannelId()) === channel && deps.doneHeldHere(waitingFor)))) {
        if (String(deps.selectedChannelId()) === channel) {
          const why = "a Done it covers was refused or undone";
          deps.setStatus(ids.length > 0 && deps.doneHeldHere(ids) ? `Marked ${count} read here, not in ${service}: ${why}.`
            : `Not marked read in ${service}: ${why}.`);
        }
        return;
      }
      if (!stands()) return;
      await deps.markReadUpstream(upstreamId);
      upstream = true;
    }
    if (!stands()) return;
    deps.setStatus(upstream ? `Marked ${count} read here and in ${service}.` : `Marked ${count} read.`);
  }

  function storedSlackOpen(): string {
    return deps.storedSlackOpen();
  }

  function upstreamServiceName(message: Message | null): string {
    // A message that names its channel is named by that channel alone (`#3471`): a hit
    // from a channel whose service isn't described must not borrow the open channel's.
    const named = message && (message as { channel_id?: unknown }).channel_id;
    for (const id of [named || deps.currentChannelId()]) {
      if (!id) continue;
      const channel = deps.channels().find((candidate) => String(candidate.id) === String(id));
      const key = channel && typeof channel.provider === "string" ? channel.provider : null;
      if (key && deps.providers().has(key)) return deps.serviceLabel(key);
      const provider = deps.providerOfChannel(id);
      if (provider && typeof provider.name === "string" && (provider.name as string).trim()) return (provider.name as string).trim();
    }
    return deps.providers().size > 1 ? "the chat service" : deps.chatServiceName();
  }

  async function copyUpstreamLink(url: unknown, service: string): Promise<boolean> {
    const copied = await writeClipboardText(String(url || ""));
    deps.setStatus(copied ? `Copied the link in ${service}.` : deps.copyRefused);
    return copied;
  }

  async function copyMessageText(text: unknown): Promise<boolean> {
    const copied = await writeClipboardText(String(text || ""));
    deps.setStatus(copied ? "Copied the message text." : deps.copyRefused);
    return copied;
  }

  function writeClipboardText(value: string): Promise<boolean> {
    return copyText(value, () => deps.clipboard() as never) as Promise<boolean>;
  }

  function channelSummary(count: number, complete: unknown, label: string): string {
    const reach = deps.historyReach();
    if (complete === true && reach.start && reach.topLevel && !reach.whole) {
      const lacking = reach.threads - reach.full;
      return `${label} — back to the first message; ${lacking} thread${lacking === 1 ? " here has" : "s here have"} ` +
        "replies not loaded";
    }
    if (complete !== true || !reach.whole) {
      return `${label} — the most recent messages; older ones are not loaded`;
    }
    if (count === 0) {
      return `no messages in ${label}`;
    }
    return `${count} message${count === 1 ? "" : "s"} from ${label}`;
  }

  function renderChannelRows(): void {
    // `#1251 scroll-single-owner`: every Main-list redraw is held by the owner — except under a
    // quick-reply hold, whose own holder places the box (`placeQuickReply`).
    if (deps.side() || deps.quickReplyHolds(deps.byId("scroll-area")) || deps.filterChanging() || deps.currentFilterHold() !== null) renderChannelRowsNow();
    else deps.holdingRows(() => renderChannelRowsNow());
  }

  function renderChannelRowsNow(): void {
    // `#206 pin-message`. The Pinned filter's list first, so that the pass below derives its rows as
    // well: it is drawn from the same messages and has to agree with the channel about every one.
    deps.syncPinnedList();
    // `#215 reply-coalesce`. The rows in the order they are meant to be in, gathered or in time
    // order, before anything below derives a row's state from where it is.
    deps.arrangeChannelRows();
    const list = deps.byId("discord-log");
    const rows = [...list.children];
    // The channel these rows belong to, read once. Every author learned on this pass was seen HERE,
    // and every bucket drawn on it is a statement about who is in THIS conversation.
    const viewing = deps.selectedChannelId();
    // Every message some LOADED message answers.
    const answered = deps.answeredBy(rows, viewing);
    // The author census FIRST and in full, because `bucketFor` asks how many other bots there are —
    // a question no single row can answer, and one whose answer must not change halfway through the
    // loop that is applying it.
    let learned = false;
    for (const row of rows) {
      learned =
        deps.noteAuthor(
          viewing,
          row.getAttribute("data-author-id"),
          row.getAttribute("data-author"),
          row.getAttribute("data-author-bot") === "true"
        ) || learned;
    }
    if (learned) {
      deps.keepSeenAuthors();
      // `#402 who-is-who-channel-box`. Only if Settings' box is on the channel that just learned
      // something. Otherwise the list is another channel's, and rebuilding it draws the same rows again.
      if (deps.settingsChannelValue() === viewing) deps.renderIdentityList();
    }
    // `#222 unread-replies`. The replies the store holds, counted once for every row's thread chip.
    const tally = deps.replyTally();
    const mainList = new Set(rows);
    // `#299 all-thread-strip`. All's rows are drawn in the left column only, never on the right.
    const inAll = deps.drawingAll();
    deps.markListView();
    // `#2276`: the dress loop as one span, its rows counted, and the per-row label measure as one
    // aggregated span inside it (#2282's B1 suspect).
    span("rows-dress", () => {
      const labels = deps.debugTally ? deps.debugTally("label-measure") : null;
      // `#2422`: a placed search result stands as placement drew it (a result card), never dressed
      // as a loaded row: a redraw keeps it, and dressing it here restyled it under the reader.
      const dressed = [...rows, ...deps.byId("pinned-log").children].filter((row) => !isPlacedHit(row));
      for (const row of dressed) {
        deps.dressChannelRow(row as HTMLElement, { tally, answered, viewing,
          inMain: deps.selectionView() === "main" && mainList.has(row), inAll: inAll && mainList.has(row) });
        // `#1836`: the row is laid out now; place its labels (header or inline).
        if (labels) labels.run(() => measureLabelRow(row as HTMLElement));
        else measureLabelRow(row as HTMLElement);
        // The linked message's mark is drawn as a row is built; a row kept or put back by a view
        // (`#1229 keyed-row-patching`) is not built again, so the pass draws the mark on it here.
        deps.drawLinkedMark(row as HTMLElement);
      }
      labels?.close();
      deps.debugNote?.("rows", dressed.length);
    });
    // `#214 reply-arrow` and `#215 reply-coalesce`. Each reply's gutter, from the rows now around it
    // and the speakers just decided for them.
    deps.renderReplyLinks();
    deps.renderOutgoingMessages();
    // Settings counts what is loaded, and this is where what is loaded changes.
    deps.renderNoiseCount();
    // `#221 read-modes`. LAST, from the read state every row has just been given: under Fold
    // read a message dealt with on this pass joins its run, and a run that grew says so.
    deps.applyReadRuns();
    // `#250 date-separators`. The days, from the rows as the runs leave them, inside whatever anchored
    // mutation drew them: a step back that brings the first row's day with it takes that day's rule off
    // the row the reader is on, and the change of height has to be part of the one the step makes. Not
    // while a filter chooses rows, which the search's pass, after this one, decides.
    if (!deps.rowsChosen()) {
      deps.drawSeams(deps.byId("discord-log"));
      deps.drawSeams(deps.byId("pinned-log"));
    }
    // `#240 reading-bookmark`. After the runs, which decide which rows are shown: the line goes above
    // the first row shown at or after its message.
    deps.placeBookmarkLine();
    // `#298 thread-card-header`. The card at the top of the right column's thread counts its replies and
    // unread as the rows' chips do, so it follows the same arrivals, reads and Done, in either column;
    // and so does the card at the top of a thread across the window.
    paintThreadCards(tally);
    // `#299 all-thread-strip`. The thread selected in All, on the rows as they now stand: a live reply of
    // it arrives at full strength, any other message dimmed.
    deps.paintAllThreadFocus();
    // `#407 unpack-row-parity`. Whatever this pass was for — a read aloud starting or ending, a pin, a
    // reply sent — the rows unpacked under the cards are dressed again with it, as message rows.
    // `cardsDrawn.dressedAfter`: not where the cards drawn next dress the one block that changed (`redrawUnpackBlock`).
    if (!deps.side() && !deps.dressedAfter()) deps.dressUnpackedRows();
    // `#540 read-aloud-desktop`. And a card whose first message a read is reading, or has asked for.
    if (!deps.side()) deps.paintReadingCards();
    // `#419 threads-view-main-messages`. Main's messages among the cards are Main's rows' messages: what
    // changed them here (a message posted from the box at the foot, an arrival, a Done) is drawn there too.
    // Drawn again only where something they draw changed (`renderSideCards`).
    if (!deps.side() && deps.mainRowsOnScreen()) deps.renderSideCards();
    // `#410 inline-reply-editor`. A reply open in the stream, under its row as the rows now stand; and
    // one waiting for its message, opened again once the message is drawn.
    if (deps.replyState().docked) deps.placeInlineReply();
    else if (deps.replyState().pending) deps.reopenPendingReply();
  }

  /**
   * `#1990 vibe-talk-archive-single-row-dress`: what one Done or put back changes on screen,
   * dressed where it stands instead of by the whole-list pass. An archive changes no author,
   * no ordering, no day and no pin membership, so the census, arrange, seams and pinned
   * rebuild of `renderChannelRowsNow` have nothing to redo; what follows an archive is the
   * acted rows' own dress, their thread roots' unread chips, the cards that tally threads,
   * and the read runs the acted rows stand in. A row that is not mounted is not mounted or
   * measured here: its dress comes from the store when a draw next mounts it.
   */
  function dressDoneRows(ids: readonly string[]): void {
    const acted = new Set(ids.map(String));
    if (acted.size === 0) return;
    const list = deps.byId("discord-log");
    const rows = [...list.children];
    const viewing = deps.selectedChannelId();
    const answered = deps.answeredBy(rows, viewing);
    const tally = deps.replyTally();
    const mainList = new Set(rows);
    const inAll = deps.drawingAll();
    const wanted = new Set<Element>();
    const threads = new Set<string>();
    // From the store, not only from mounted rows: an acted reply in another view (marked
    // Done by a sent reply, put back by Undo on Main) still names its thread, whose root
    // on screen counts its unread replies.
    for (const message of deps.heldMessages()) {
      if (!acted.has(String((message as Message).id))) continue;
      const thread = deps.threadOf(message);
      if (thread) threads.add(String(thread));
    }
    for (const row of rows) {
      const held = deps.idsOf(row as HTMLElement);
      if (!held.some((id) => acted.has(id))) continue;
      wanted.add(row);
      // The rows immediately beside an acted row: read runs and arrows are drawn from
      // neighbours, and a run that takes in or lets go of the acted row re-dresses them.
      const at = rows.indexOf(row);
      if (rows[at - 1]) wanted.add(rows[at - 1] as Element);
      if (rows[at + 1]) wanted.add(rows[at + 1] as Element);
      for (const message of rowMessages(row as HTMLElement)) {
        const thread = deps.threadOf(message);
        if (thread) threads.add(String(thread));
      }
    }
    // Thread roots: their chips count unread replies from the same tally.
    if (threads.size > 0) {
      for (const row of rows) {
        const held = rowMessages(row as HTMLElement);
        if (held.some((message) => {
          const thread = (message as { thread?: { is_root?: boolean } }).thread;
          return Boolean(thread) && thread?.is_root === true && threads.has(String(deps.threadOf(message) || ""));
        })) wanted.add(row);
      }
    }
    // Copies of the acted messages: the pinned list's, and rows unpacked under cards.
    for (const row of [...deps.byId("pinned-log").children]) {
      if (deps.idsOf(row as HTMLElement).some((id) => acted.has(id))) wanted.add(row);
    }
    for (const row of [...deps.byId("thread-list").querySelectorAll("li")]) {
      if (deps.idsOf(row as HTMLElement).some((id) => acted.has(id))) wanted.add(row);
    }
    for (const row of wanted) {
      deps.dressChannelRow(row as HTMLElement, { tally, answered, viewing,
        inMain: deps.selectionView() === "main" && mainList.has(row as Element), inAll: inAll && mainList.has(row as Element) });
      measureLabelRow(row as HTMLElement);
      deps.drawLinkedMark(row as HTMLElement);
    }
    deps.applyReadRuns();
    paintThreadCards(tally);
  }

  /** The thread cards that tally threads, at the side and across the window (`#298`). */
  function paintThreadCards(tally: ReplyTally): void {
    deps.paintSideThreadCard(tally);
    if (!deps.side() && deps.selectionView() === "thread") deps.paintThreadCard(deps.leftEl("thread-card"), deps.openThreadChoice(), tally);
  }

  return {
    rowMenus, emptyMessage, mayLeadToReplies, hiddenEmpty, glom, regroupChannelRows,
    channelRowFrame, editedMark, reactionStrip, discordNode, closeRowMenuOutside,
    closeRowMenuOnEscape, markReadThroughHere, storedSlackOpen, upstreamServiceName,
    copyUpstreamLink, copyMessageText, writeClipboardText, channelSummary, renderChannelRows, renderChannelRowsNow,
    dressDoneRows,
  };
}
