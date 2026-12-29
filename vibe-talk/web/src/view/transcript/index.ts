// The Transcripts view (`#1608 agent-transcripts-timeline`): agent · day
// trace threads and their chunks, the one home of transcript posts.
// No thread names, no raw-feed rows: a day opens at its newest chunk,
// follows what arrives, and steps back a window at a time as the reader
// scrolls up (`#1886 vibe-talk-transcripts-view` part B). A search hit
// can open the day at its message, in context.

import {
  chunkHeld,
  chunkMatches,
  filterTranscripts,
  mergeChunks,
  pickAnchor,
  sortChunks,
  sortTranscripts,
  transcriptLabel,
} from "../../core/transcripts/index.ts";
import type { TranscriptPlace, TranscriptWindow } from "../../core/transcripts/index.ts";
import { systemKind } from "../../core/channels/index.ts";
import { messageTimeLabel } from "../../present/time/index.ts";
import { dressSystemMark, systemChip } from "../dom/index.ts";
import type { TranscriptThread } from "../../core/transcripts/index.ts";

/** A served message, the parts this view reads. */
export interface TranscriptMessage {
  id: string;
  timestamp: string;
  content: string;
  author?: string;
  /** A resolved sent message standing vestigial in the timeline (`#1886` part C). */
  sent_vestigial?: boolean;
  /** The server's stamp, where this stands in its own infrastructure (`#3469`). */
  system?: unknown;
  /** Its thread, for the tint of a vestigial entry and its own stamp. */
  thread?: { id?: string; hue?: number | null; system?: unknown } | null;
}

/** What the Transcripts view asks of the page. */
export interface TranscriptsDependencies {
  el(id: string): HTMLElement;
  api(path: string): Promise<unknown>;
  captureCredential?(): () => boolean;
  intoView?(element: Element, block: string): void;
  setStatus?(text: string): void;
  /** Run `fn` every `ms` until the answer is called; the follow timer. */
  every?(ms: number, fn: () => void): () => void;
  /** Open a sent message's thread in the channel view (`#1886` part C). */
  openSentThread?(message: TranscriptMessage): void;
  /** Note where the reader is, for a reload to restore (`#2153`). */
  notePlace?(place: TranscriptPlace | null): void;
  /** The open levels changed (a day opened or closed): sync the history (`#3359`). */
  onLevelChange?(): unknown;
}

/** Chunks asked for per window, the server's own page size. */
export const DAY_WINDOW = 50;
/** How often an open day looks for newer chunks while it is followed. */
export const FOLLOW_MS = 4_000;
/** `#3203`: follow-interval re-reads one pending day makes at most. */
export const TRANSCRIPT_PENDING_MAX_RETRIES = 45;
/** `#3203`: older windows one target walk reads at most. */
export const TRANSCRIPT_TARGET_WINDOWS = 50;

/**
 * A chunk's time the way the channel rows say it (`#1608` review): the
 * page's own formatter on the reader's clock — Eastern for the owner —
 * never a raw ISO stamp. A time that cannot be parsed shows as sent.
 */
export function chunkWhen(chunk: { timestamp: string }): string {
  const at = Date.parse(chunk.timestamp);
  if (Number.isNaN(at)) return String(chunk.timestamp || "");
  return messageTimeLabel({ timestamp: chunk.timestamp });
}

/** The Transcripts view's commands. */
export interface TranscriptsView {
  /** Whether the Transcripts screen is the one showing. */
  active(): boolean;
  /** Whether a day is open over the index: its own history level (`#3359`). */
  dayOpen(): boolean;
  /** Show the index, loading it first where it has never loaded. */
  open(): Promise<void>;
  /** Leave the screen (the caller shows another view). */
  close(): void;
  /** Reload the index from the server (store-only there). */
  refresh(): Promise<void>;
  /** Open one agent-day at a message: the search hit's way in. */
  openAt(hit: { channel_id: string; thread?: { id: string } | null; id: string }): Promise<void>;
  /** The scoped search text changed: filter the index and the open day. */
  searchChanged(): void;
  /** Back from an open day to the index. */
  closeDay(): void;
  /** Load the next older window of the open day, where there is one. */
  loadOlder(): Promise<void>;
  /** Where the reader is now, for the UI-state record (`#2153`). */
  place(): TranscriptPlace | null;
  /** Restore a saved place after a reload: its day, at its chunk (`#2153`). */
  restore(place: TranscriptPlace): Promise<void>;
  /**
   * The system-messages toggle moved (`#3469`): a day's chunks and cursor were read under one
   * flag, so an open day is read again whole and a day left behind is let go. The index itself
   * isn't flagged and stays.
   */
  rereadDay(): void;
  /**
   * The credential went (`#3469` review): the index with the day, since both were
   * read with that token, and the follow timer stops rather than asking again.
   * `loaded` goes too, so the next visit reads the index afresh instead of
   * drawing an empty one it believes it already has.
   */
  forget(): void;
}

/** Create the view over its panel in the page. */
export function createTranscriptsView(deps: TranscriptsDependencies): TranscriptsView {
  let active = false;
  let loaded = false;
  let rows: TranscriptThread[] = [];
  let openRow: TranscriptThread | null = null;
  let chunks: TranscriptMessage[] = [];
  let nextBefore: string | null = null;
  let hasMore = false;
  let loadingOlder = false;
  let following = true;
  let highlightId = "";
  /** Sent messages the reader has opened out of their vestigial line. */
  const expandedSent = new Set<string>();
  let stopFollow: (() => void) | null = null;
  let listening = false;
  // `#1886` addendum-1 (b): which showing of the view async reads belong
  // to. Leaving the view (or a day) bumps it, and a read that lands
  // after counts for nothing - it neither renders nor moves the
  // scroller the reader has since taken to another view.
  let generation = 0;
  const capture = (): (() => boolean) => deps.captureCredential?.() ?? (() => true);
  // The index's own (`#3469` fold), because the day's generation says
  // something the index isn't part of. `rereadDay` bumps that one before it
  // asks whether a day is open — it has to, since a day read can be on the
  // wire with `openRow` still null, and returning early would leave that
  // window current under a cursor from the other flag. Borrowing it for the
  // index meant a toggle during the first index read discarded an index the
  // toggle is documented to keep, and nothing re-asked, so the reader got
  // an empty index until they left and came back. Only `refresh` and
  // `forget` move this one.
  let indexGeneration = 0;
  let olderBound = false;
  // `#3203`: a day whose class is not known yet, how many interval
  // re-reads it has had, and where it was headed — a search target to
  // centre (`offset` null) or a saved anchor at its offset — so the
  // landed window reruns the same bounded walk, never lands silently
  // at the newest chunk instead.
  let classificationPending = false;
  let pendingAttempts = 0;
  let pendingReading = false;
  let pendingTarget: { id: string; offset: number | null } | null = null;

  const panel = () => deps.el("transcripts-view");
  const scroller = (): HTMLElement => deps.el("scroll-area");
  const atBottom = (): boolean => {
    const area = scroller();
    return area.scrollHeight - area.scrollTop - area.clientHeight < 160;
  };
  const toBottom = (): void => {
    const area = scroller();
    area.scrollTop = area.scrollHeight;
  };

  // `#2153`: the reader's place is a chunk, not a pixel count. Capturing
  // the anchor chunk and its offset before a redraw and putting that
  // same chunk back at that offset after it keeps the eye on the same
  // words while windows land above or below — where the old
  // scroll-height delta broke whenever anything over the log changed
  // height (the Earlier button, the title) or the reader scrolled
  // while a read was out.
  function captureAnchor(): { id: string; offset: number } | null {
    const area = scroller();
    const areaTop = area.getBoundingClientRect().top;
    const geometry = [...deps.el("transcripts-log").querySelectorAll("[data-transcript-message]")]
      .map((item) => {
        const rect = item.getBoundingClientRect();
        return {
          id: (item as HTMLElement).dataset.transcriptMessage || "",
          top: rect.top - areaTop + area.scrollTop,
          bottom: rect.bottom - areaTop + area.scrollTop,
        };
      });
    return pickAnchor(geometry, area.scrollTop);
  }

  function restoreAnchor(anchor: { id: string; offset: number }): void {
    const area = scroller();
    const target = deps.el("transcripts-log")
      .querySelector(`[data-transcript-message="${CSS.escape(anchor.id)}"]`);
    if (!target) return;
    area.scrollTop += target.getBoundingClientRect().top - area.getBoundingClientRect().top - anchor.offset;
  }

  /** Where the reader is now, as a reload restores it (`#2153`). */
  function currentPlace(): TranscriptPlace | null {
    if (!active) return null;
    if (!openRow) return { channel: "", thread: "", anchor: null, atNewest: false, offset: 0 };
    const newest = atBottom();
    const anchor = captureAnchor();
    return {
      channel: String(openRow.channel.id),
      thread: openRow.thread_id,
      anchor: newest && chunks.length > 0 ? String(chunks[chunks.length - 1]!.id) : anchor ? anchor.id : null,
      atNewest: newest,
      offset: anchor ? anchor.offset : 0,
    };
  }

  function notePlace(): void {
    if (deps.notePlace) deps.notePlace(currentPlace());
  }

  function renderList(): void {
    const list = deps.el("transcripts-list");
    const query = (deps.el("transcripts-search") as HTMLInputElement).value || "";
    const shown = filterTranscripts(sortTranscripts(rows), query);
    list.replaceChildren();
    for (const row of shown) {
      const item = document.createElement("li");
      const button = document.createElement("button");
      button.setAttribute("type", "button");
      button.className = "transcript-row";
      button.dataset.channel = String(row.channel.id);
      button.dataset.thread = row.thread_id;
      button.textContent = transcriptLabel(row);
      button.addEventListener("click", () => { void openDay(row, ""); });
      item.append(button);
      list.append(item);
    }
    const note = deps.el("transcripts-note");
    note.textContent = rows.length === 0
      ? "No agent transcripts yet."
      : shown.length === 0
        ? "No transcripts match."
        : "";
  }

  function renderDay(): void {
    // `#2153`: a redraw keeps the reader's chunk at its offset, unless
    // a search hit is being landed (it centres, below).
    const anchor = highlightId === "" ? captureAnchor() : null;
    const log = deps.el("transcripts-log");
    const query = (deps.el("transcripts-search") as HTMLInputElement).value || "";
    log.replaceChildren();
    for (const chunk of chunks) {
      if (!chunkMatches(chunk.content, query)) continue;
      const item = document.createElement("li");
      item.dataset.transcriptMessage = String(chunk.id);
      const when = document.createElement("div");
      when.className = "transcript-when";
      when.textContent = chunkWhen(chunk);
      const body = document.createElement("div");
      body.className = "transcript-body";
      if (chunk.sent_vestigial) {
        // `#1886` part C: a chat message the agent sent, standing in
        // the timeline where it happened - small and tinted with its
        // thread's colour until tapped, then its full words, as a
        // regular card shows them.
        const open = expandedSent.has(String(chunk.id));
        item.className = open ? "transcript-chunk transcript-sent transcript-sent-open" : "transcript-chunk transcript-sent";
        item.setAttribute("role", "button");
        item.setAttribute("aria-expanded", String(open));
        if (chunk.thread && typeof chunk.thread.hue === "number") {
          item.style.setProperty("--thread-hue", String(chunk.thread.hue));
        }
        const who = chunk.author ? `${chunk.author} sent` : "sent";
        if (open) {
          // The regular message card (`#1886` part C, owner thread
          // 213): the rows' own anatomy - author and time on the meta
          // line, the full words in the body, and the thread's chip
          // and actions at hand. The chip and Reply go to the message's
          // thread in the channel view; Close folds the card back. Close
          // rather than Done for every sent card (`#3469` review): it never
          // dismissed anything, and infrastructure shouldn't meet a word
          // for a read state it hasn't got in the one place it stands.
          item.classList.add("discord-message");
          const meta = document.createElement("div");
          meta.className = "meta";
          const authorEl = document.createElement("span");
          authorEl.className = "msg-author";
          authorEl.textContent = String(chunk.author || "");
          const timeEl = document.createElement("span");
          timeEl.className = "msg-time";
          timeEl.textContent = chunkWhen(chunk);
          meta.append(authorEl, timeEl, systemChip());
          body.textContent = chunk.content;
          const actions = document.createElement("div");
          actions.className = "transcript-sent-actions";
          const threadId = chunk.thread && chunk.thread.id ? String(chunk.thread.id) : "";
          const chip = document.createElement("button");
          chip.setAttribute("type", "button");
          chip.className = "chip";
          chip.textContent = "Thread";
          chip.title = "Open this message's thread";
          const reply = document.createElement("button");
          reply.setAttribute("type", "button");
          reply.textContent = "Reply";
          const done = document.createElement("button");
          done.setAttribute("type", "button");
          done.textContent = "Close";
          const goThread = (event: Event): void => {
            event.stopPropagation();
            if (threadId !== "" && deps.openSentThread) deps.openSentThread(chunk);
          };
          chip.addEventListener("click", goThread);
          reply.addEventListener("click", goThread);
          done.addEventListener("click", (event) => {
            event.stopPropagation();
            expandedSent.delete(String(chunk.id));
            renderDay();
          });
          actions.append(chip, reply, done);
          item.append(meta, body, actions);
        } else {
          const first = chunk.content.split("\n")[0] || "";
          body.textContent = `${who}: ${first.length > 90 ? `${first.slice(0, 90)}…` : first}`;
          body.append(systemChip());
          item.append(body);
        }
        item.addEventListener("click", () => {
          if (open) expandedSent.delete(String(chunk.id));
          else expandedSent.add(String(chunk.id));
          renderDay();
        });
      } else {
        item.className = "transcript-chunk";
        body.textContent = chunk.content;
        when.append(systemChip());
        item.append(when, body);
      }
      // Marked in words where it stands (`#3469` review), as a channel row is:
      // the server stamps a shown reference to its definition answer precisely
      // because that reference is how infrastructure reached this view unmarked.
      // The vestigial quietness stays — that's where the entry stands, not a read
      // state — and Thread and Reply stay too, since replying surfaces it.
      dressSystemMark(item, systemKind(chunk));
      log.append(item);
    }
    deps.el("transcripts-title").textContent = openRow ? transcriptLabel(openRow) : "";
    deps.el("transcripts-day").hidden = openRow === null;
    deps.el("transcripts-list").hidden = openRow !== null;
    const older = deps.el("transcripts-older") as HTMLButtonElement;
    older.hidden = openRow === null || !hasMore;
    older.disabled = loadingOlder;
    older.textContent = loadingOlder ? "Loading earlier chunks…" : "Earlier chunks";
    if (highlightId !== "") {
      const target = log.querySelector(`[data-transcript-message="${CSS.escape(highlightId)}"]`);
      if (target) {
        target.classList.add("transcript-highlight");
        if (deps.intoView) deps.intoView(target, "center");
      }
      highlightId = "";
    } else if (anchor) {
      restoreAnchor(anchor);
    }
  }

  function dayPath(row: TranscriptThread, before: string | null): string {
    const base = `/api/v1/transcripts/${encodeURIComponent(String(row.channel.id))}/${encodeURIComponent(row.thread_id)}`;
    const query = before === null ? `?limit=${DAY_WINDOW}` : `?limit=${DAY_WINDOW}&before=${encodeURIComponent(before)}`;
    return base + query;
  }

  async function readWindow(row: TranscriptThread, before: string | null): Promise<TranscriptWindow<TranscriptMessage>> {
    return await deps.api(dayPath(row, before)) as TranscriptWindow<TranscriptMessage>;
  }

  /** Step back, bounded, until `target` is held; false where superseded. */
  async function walkToTarget(gen: number, row: TranscriptThread, target: string, stands: () => boolean): Promise<boolean> {
    for (let windows = 0; windows < TRANSCRIPT_TARGET_WINDOWS; windows += 1) {
      if (target === "" || chunkHeld(chunks, target) || !hasMore || nextBefore === null) break;
      const cursor = nextBefore;
      const older = await readWindow(row, cursor);
      if ((gen !== generation || !stands())) return false;
      chunks = mergeChunks(chunks, older.messages || []);
      nextBefore = older.next_before ?? null;
      hasMore = older.has_more === true && nextBefore !== null;
      // A pending or repeated cursor makes no progress: stop rather
      // than ask the same step for ever.
      if (nextBefore === cursor) break;
    }
    if (target !== "" && !chunkHeld(chunks, target)) {
      deps.setStatus?.("That chunk is not in the transcript windows read yet.");
    }
    return true;
  }

  function adoptWindow(answer: TranscriptWindow<TranscriptMessage>): void {
    chunks = sortChunks(answer.messages || []);
    nextBefore = answer.next_before ?? null;
    hasMore = answer.has_more === true && nextBefore !== null;
    loadingOlder = false;
  }

  function beginPending(target: { id: string; offset: number | null } | null): void {
    classificationPending = true;
    pendingAttempts = 0;
    pendingReading = false;
    pendingTarget = target;
    deps.setStatus?.("This transcript is still being read.");
  }

  function endPending(): void {
    classificationPending = false;
    pendingAttempts = 0;
    pendingReading = false;
    pendingTarget = null;
  }

  /**
   * Let the open day's contents go whole — chunks, cursor, pending class, the
   * follow timer — while `openRow` keeps saying which day it is. The toggle's
   * re-read (`rereadDay`) and closing the day both come through here, so neither
   * can leave a timer or a cursor standing over rows that have gone.
   */
  function clearDay(): void {
    endPending();
    stopFollow?.();
    stopFollow = null;
    chunks = [];
    nextBefore = null;
    hasMore = false;
    loadingOlder = false;
    highlightId = "";
    expandedSent.clear();
  }

  async function openDay(row: TranscriptThread, atMessage: string, given?: number): Promise<void> {
    // Read first, swap after: the day on screen stays until its
    // replacement is in hand (no placeholder flash, `#1886` part B). A caller
    // that has already cleared the day hands its generation in (`rereadDay`),
    // rather than letting this bump again and make the clear's own generation
    // the stale one.
    const stands = capture();
    if (!stands()) return;
    const gen = given ?? ++generation;
    const answer = await readWindow(row, null);
    if ((gen !== generation || !stands())) return;
    openRow = row;
    expandedSent.clear();
    adoptWindow(answer);
    following = atMessage === "";
    highlightId = "";
    if (answer.classification_pending === true) {
      beginPending(atMessage === "" ? null : { id: atMessage, offset: null });
    } else {
      endPending();
      highlightId = atMessage;
      if (!(await walkToTarget(gen, row, atMessage, stands))) return;
    }
    renderDay();
    if (atMessage === "") toBottom();
    notePlace();
    startFollow();
    deps.onLevelChange?.();
  }

  async function loadOlder(): Promise<void> {
    if (!openRow || !hasMore || loadingOlder || nextBefore === null) return;
    loadingOlder = true;
    const stands = capture();
    if (!stands()) return;
    const gen = generation;
    renderDay();
    try {
      const answer = await readWindow(openRow, nextBefore);
      // Left the view (or the day) while this read was out: it counts
      // for nothing here (addendum-1 (b)).
      if ((gen !== generation || !stands())) return;
      chunks = mergeChunks(chunks, answer.messages || []);
      nextBefore = answer.next_before ?? null;
      hasMore = answer.has_more === true && nextBefore !== null;
    } finally {
      // Only this generation's window unlocks the step back: an overtaken one
      // clearing the flag would let a second walk out beside its replacement.
      if ((gen === generation && stands())) loadingOlder = false;
      // renderDay's anchor keep is measured as the new window lands,
      // so a reader who scrolled while the read was out keeps the
      // place they scrolled to, not the one the read started from.
      if ((gen === generation && stands())) {
        renderDay();
        notePlace();
      }
    }
  }

  /** One interval re-read of a pending day (`#3203`), followed or not. */
  async function pollPending(): Promise<void> {
    if (!active || !openRow || !classificationPending || pendingReading) return;
    const row = openRow;
    const stands = capture();
    if (!stands()) return;
    const gen = generation;
    pendingAttempts += 1;
    pendingReading = true;
    const stop = (text: string): void => {
      endPending();
      stopFollow?.();
      stopFollow = null;
      deps.setStatus?.(text);
    };
    let answer: TranscriptWindow<TranscriptMessage>;
    try {
      answer = await readWindow(row, null);
    } catch (error) {
      // Only this generation's poll unlocks the next one (`#3469` review), as
      // the step back beside it already worked: clearing the flag for a day
      // the toggle replaced would let a second poll out beside its own.
      if ((gen !== generation || !stands())) return;
      pendingReading = false;
      if ((error as { status?: unknown } | null)?.status === 404) {
        stop("That is not a transcript thread.");
      } else if (pendingAttempts >= TRANSCRIPT_PENDING_MAX_RETRIES) {
        stop("This transcript is still being read; it has not landed yet.");
      }
      return;
    }
    if ((gen !== generation || !stands())) return;
    pendingReading = false;
    if (answer.classification_pending === true) {
      if (pendingAttempts >= TRANSCRIPT_PENDING_MAX_RETRIES) {
        stop("This transcript is still being read; it has not landed yet.");
      }
      return;
    }
    // The first real answer whole, cursor included: merging it into the
    // empty pending day would lose the way back.
    const target = pendingTarget;
    endPending();
    adoptWindow(answer);
    if (target && !(await walkToTarget(gen, row, target.id, stands))) return;
    if (target && target.offset === null) highlightId = target.id;
    renderDay();
    if (target && target.offset !== null) restoreAnchor({ id: target.id, offset: target.offset });
    else if (!target) toBottom();
    notePlace();
  }

  /** Bring an open day up to its newest chunk, where it is followed. */
  async function followNew(): Promise<void> {
    if (!active || !openRow) return;
    const stands = capture();
    if (!stands()) return;
    const gen = generation;
    const answer = await readWindow(openRow, null);
    if ((gen !== generation || !stands()) || answer.classification_pending === true) return;
    const merged = mergeChunks(chunks, answer.messages || []);
    if (merged.length === chunks.length && chunks.every((chunk, at) => chunk.id === merged[at]?.id)) return;
    chunks = merged;
    // `#2153`: pinned is decided as the new chunks land, not from a
    // scroll event the redraw itself fired: a reader at the bottom
    // stays pinned to the new foot; anyone else keeps their chunk.
    const pinned = atBottom();
    renderDay();
    if (pinned) toBottom();
    notePlace();
  }

  function startFollow(): void {
    stopFollow?.();
    stopFollow = null;
    if (!deps.every) return;
    stopFollow = deps.every(FOLLOW_MS, () => {
      if (classificationPending) void pollPending();
      else if (following) void followNew().catch(() => {});
    });
  }

  async function refresh(): Promise<void> {
    // The index answers to a generation too (`#3469` review): it had no guard
    // at all, so a slow index could land after a forget and mark itself
    // loaded. Its own, taken afresh here (`#3469` fold), which also settles
    // two refreshes racing — the later ask is the one whose answer stands,
    // whatever order they land in.
    const stands = capture();
    if (!stands()) return;
    const gen = ++indexGeneration;
    const answer = await deps.api("/api/v1/transcripts") as { transcripts?: TranscriptThread[] };
    if ((gen !== indexGeneration || !stands())) return;
    rows = answer.transcripts || [];
    loaded = true;
    // Kept without drawing where the reader has left. The index is true
    // whoever is looking at it, and the next visit draws it; rendering now
    // would touch a scroller and a log another view has since taken.
    if (!active) return;
    if (openRow) renderDay();
    else renderList();
  }

  // The scroll that steps a day back, and the follow that a scroll away
  // pauses: one listener on the shared scroller, live while this view is.
  const onScroll = (): void => {
    if (!active || !openRow) return;
    following = atBottom();
    notePlace();
    const area = scroller();
    if (area.scrollTop < 240) void loadOlder();
  };

  return {
    active: () => active,
    dayOpen: () => active && openRow !== null,
    async open() {
      const stands = capture();
      if (!stands()) return;
      active = true;
      panel().hidden = false;
      if (!listening) {
        listening = true;
        scroller().addEventListener("scroll", onScroll);
      }
      if (!olderBound) {
        olderBound = true;
        deps.el("transcripts-older").addEventListener("click", () => { void loadOlder(); });
      }
      if (!loaded) { await refresh(); if (!stands()) return; }
      else if (openRow) renderDay();
      else renderList();
      notePlace();
    },
    close() {
      active = false;
      generation += 1;
      // The day is kept for the return, but its in-flight window belongs to the
      // generation just ended and won't unlock the step back itself.
      loadingOlder = false;
      endPending();
      panel().hidden = true;
      stopFollow?.();
      stopFollow = null;
      notePlace();
    },
    refresh,
    async openAt(hit) {
      const stands = capture();
      if (!stands()) return;
      const threadId = hit.thread ? String(hit.thread.id) : "";
      if (!loaded) await refresh();
      // The index landing after the reader left is kept, but it doesn't
      // carry this hit into a day nobody is looking at.
      if (!active || !stands()) return;
      const row = rows.find(
        (one) => String(one.channel.id) === String(hit.channel_id) && one.thread_id === threadId,
      ) || rows.find((one) => String(one.channel.id) === String(hit.channel_id));
      if (!row) {
        if (deps.setStatus) deps.setStatus("That transcript is not in the local index yet.");
        return;
      }
      await openDay(row, String(hit.id));
    },
    searchChanged() {
      if (openRow) renderDay();
      else renderList();
    },
    closeDay() {
      generation += 1;
      clearDay();
      openRow = null;
      renderList();
      deps.el("transcripts-day").hidden = true;
      deps.el("transcripts-list").hidden = false;
      deps.el("transcripts-title").textContent = "";
      notePlace();
      deps.onLevelChange?.();
    },
    loadOlder,
    rereadDay() {
      // The generation first: a window already on the wire is re-issued by the central client
      // under the new flag, but its cursor is the old state's, so it mustn't merge into anything.
      // Then the day goes, synchronously (`#3469` review) — the one exception to reading first
      // and swapping after, because what stands there is exactly what the reader just hid.
      // Leaving it up for the length of a slow re-read left its chunks, its cursor and its
      // follow timer in the new generation, where a tick or a scroll up would merge new-flag
      // answers around hidden references (merging never deletes) or overwrite the new cursor
      // with an old one; a failed re-read would have kept doing that indefinitely.
      const stands = capture();
      if (!stands()) return;
      const gen = ++generation;
      clearDay();
      if (!openRow) return;
      const row = openRow;
      if (!active) {
        openRow = null;
        // Drawn too, although nobody can see it: `open()` only renders the list where
        // no day stands, so nothing between here and the next visit would touch the
        // hidden flags or the log, and the day's last drawing — references the reader
        // just hid included — would come back on screen over a hidden index.
        renderDay();
        return;
      }
      // Empty under its own title: `openRow` stands, so the day is still open and Back meets
      // no invented level change. A failure lands here too, with the status line and no timer
      // — follow merges without adopting a cursor, so restarting it would rebuild a day with
      // no way back; Back and reopen, or another toggle, reads it whole.
      renderDay();
      // At its newest chunk rather than its old anchor: the anchor may be exactly what was
      // just hidden, and walking the whole day for it would only say so slowly.
      void openDay(row, "", gen)
        .catch(() => {
          if ((gen === generation && stands())) deps.setStatus?.("That transcript couldn't be read again.");
        });
    },
    forget() {
      generation += 1;
      // The one other mover of the index's generation: an index on the wire
      // was read with the credential that went, so it can't land and mark
      // itself loaded over the clear.
      indexGeneration += 1;
      clearDay();
      openRow = null;
      rows = [];
      loaded = false;
      // Drawn empty whichever screen stands: a hidden log nobody touches would
      // otherwise bring the day back on the next visit, as `rereadDay` says.
      renderList();
      renderDay();
      deps.el("transcripts-day").hidden = true;
      deps.el("transcripts-list").hidden = false;
      deps.el("transcripts-title").textContent = "";
    },
    place: () => currentPlace(),
    async restore(place) {
      // A reload's way back (`#2153`): the index first (it says whether
      // the day is still there), then the day at its saved chunk —
      // stepping back a window at a time until the chunk is held, as
      // a search hit does, then putting the chunk at its saved offset
      // instead of centring it.
      const opening = capture();
      if (!opening()) return;
      await this.open();
      if (!opening() || !active || !place || place.thread === "") return;
      const row = rows.find(
        (one) => String(one.channel.id) === place.channel && one.thread_id === place.thread,
      );
      if (!row) {
        if (deps.setStatus) deps.setStatus("That transcript is not in the local index yet.");
        return;
      }
      const stands = capture();
      if (!stands()) return;
      const gen = ++generation;
      const answer = await readWindow(row, null);
      if ((gen !== generation || !stands())) return;
      openRow = row;
      expandedSent.clear();
      adoptWindow(answer);
      following = place.atNewest;
      highlightId = "";
      if (answer.classification_pending === true) {
        beginPending(place.anchor && !place.atNewest ? { id: place.anchor, offset: place.offset } : null);
        renderDay();
        if (place.atNewest) toBottom();
      } else {
        endPending();
        if (place.anchor && !(await walkToTarget(gen, row, place.anchor, stands))) return;
        renderDay();
        if (place.atNewest) toBottom();
        else if (place.anchor) restoreAnchor({ id: place.anchor, offset: place.offset });
      }
      notePlace();
      startFollow();
      deps.onLevelChange?.();
    },
  };
}
