// The Discuss panel's DOM (`catchup-side-agent`): catch-up over the channel or thread
// on screen. Opening asks nothing of the model (`discuss-summarize-button`): it reads
// the scope's unread preview from the cache and offers "[N] unread, [K] hours
// since [HH:MM]" beside Summarize — one bound with three linked ends (`#1524`,
// K rounded up from the start to now) — and only that press POSTs. While
// a request is in flight nothing starts another. The answer's model text is set as
// text only, never as markup, and the footer — which unread messages the summary
// covers, a jump link for each, and Mark read / Mark unread over exactly the
// server's markable ids — is drawn from the structured fields, never parsed out of
// the model's words. Construction does nothing: no element is looked up and nothing
// is fetched until `mount` wires the controls and `openWith` is called.
//
// The answer's wire types are the generated contract's (`CatchupResponse` and its
// parts); the panel narrows the decoded body to the fields it reads.

import { createListening, foldSectionsByHeading, insertSanitizedHtml, openSectionKeys, setAllSections, setClassWord } from "../dom/index.ts";
import { hasWord } from "./strikes.ts";
import { createStrikeIndex, type StrikeFacts } from "./strikeindex.ts";
import { createTimelineSplit, splitLatestPair, timelineEntryKey } from "./split.ts";
import { createComposerKeys } from "../composer/index.ts";
import { withoutTimestampCitations } from "../../foundation/index.ts";
export { withoutTimestampCitations };
import { deepLinkRefFrom } from "../../foundation/index.ts";
import type { MessageLinkRef } from "../../foundation/index.ts";
import type { ClockPort } from "../../ports/index.ts";

/** `#3202`: the first re-preview of a thread page fetched behind the held answer. */
export const DISCUSS_PREVIEW_RETRY_BASE_MS = 1000;
/** `#3202`: the longest wait between those re-previews, doubling from the base. */
export const DISCUSS_PREVIEW_RETRY_MAX_MS = 8000;
/** `#3202`: re-previews one opening makes at most, then it stops and says so. */
export const DISCUSS_PREVIEW_MAX_RETRIES = 90;
import type {
  CatchupFooterLink as WireFooterLink,
  CatchupStamp as WireStamp,
  CatchupWindow as WireWindow,
} from "../../contract/index.ts";

/**
 * Whether one failure is the credential session saying the answer
 * belongs to a credential that no longer stands (`#3469` review). The
 * panel may not import `core/api`, so it reads the mark the session
 * left on the error, as the channel scope already does. Most handlers
 * here never need it — the generation the forget moves already turns
 * their late answers away — but a mark captures no generation.
 */
export function credentialStale(error: unknown): boolean {
  return typeof error === "object" && error !== null
    && (error as { credentialStale?: unknown }).credentialStale === true;
}

/** What one catch-up asks for: a thread, or the channel in `view` when `thread_id` is null. */
export interface CatchupRequestBody {
  thread_id: string | null;
  view: "flat" | "main";
  /** The bound's start (Unix ms): only messages at/after it are covered. */
  since_ms: number | null;
  /** `#1843`: exactly these messages are covered (the uncovered set); absent uses the bound. */
  message_ids?: string[];
}

/** One unread message in a preview, oldest first in its list. */
export interface CatchupUnreadRef {
  id: string;
  at_ms: number | null;
  label: string;
}

/** A scope's shape before any model is asked, narrowed to what the bound needs. */
export interface CatchupPreview {
  window: CatchupWindow | null;
  unread: CatchupUnreadRef[];
  /** One missing thread page is being fetched behind this held answer (`#3202`). */
  fetch_pending?: boolean;
}

/** The window the server read, as far as the panel reports it. */
export type CatchupWindow = Pick<WireWindow, "count" | "unread_count" | "read_count" | "noise_hidden"> & {
  /** System messages inside the bounds, left out and counted (`#3469` review). Absent from an older record, as none. */
  system_hidden?: number;
  /** Whether older messages exist outside the window (`#1761`). */
  truncated?: boolean;
  /** Whether fetching those older messages stopped refused (`#1761`). */
  fetch_blocked?: boolean;
};

/** One covered message the footer links to. */
export type CatchupFooterLink = WireFooterLink;

/** The server's timing and size stamp; token counts are null unless really reported. */
export type CatchupStamp = WireStamp;

/** One catch-up answer, narrowed to the fields the panel reads. */
export interface CatchupAnswer {
  window: CatchupWindow | null;
  unread_ids: string[];
  markable_ids: string[];
  /** The cited subset (`#1350`), narrowed here for the record's restore. */
  cited_ids: string[];
  /** The latest Update's cited ids (`#1388` landing 2); absent draws none fresh. */
  fresh_ids: string[];
  footer_links: CatchupFooterLink[];
  text: string;
  /** The answer as the server's sanitized render (`#1349`); empty draws `text` plain. */
  text_html: string;
  /** Terms the answer said it did not understand (`#1351`), drawn collapsed. */
  unknown_terms: string[];
  stamp: CatchupStamp | null;
  /** Backend slug that produced this summary (e.g. `codex_session`, `claude_session`, `gemini_api`). */
  backend?: string;
  /** Wire dialect it spoke where the backend has one (`#3457`); absent from an older record. */
  dialect?: string;
  /** Model name that produced this summary. */
  model?: string;
  /** `#3233`: an unattended daily summary over 24 hours, read or not. */
  daily?: boolean;
}

/** Where a catch-up is aimed: the parent channel always, and a thread where one is open. */
export interface DiscussScope {
  channelId: string;
  threadId: string | null;
  view: "flat" | "main";
  label: string;
}

/** `#1811`. The panel title for one scope: main channel, or thread slug. */
export function discussTitle(scope: DiscussScope): string {
  if (scope.threadId === null) return "Discuss: main channel";
  // `#1841`: an unnamed thread scope is still a thread, never the channel.
  return scope.label ? `Discuss: thread ${scope.label}` : "Discuss: thread";
}

/** What the panel asks of the page. Every function is read on use, never at construction. */
export interface DiscussPanelDependencies {
  byId(id: string): HTMLElement;
  /** POST one catch-up for `channelId`; answers the decoded body as `unknown`. */
  catchupPost(channelId: string, body: CatchupRequestBody): Promise<unknown>;
  /** GET the scope's unread preview for `channelId`; spends no model call. */
  catchupPreview(channelId: string, scope: DiscussScope): Promise<unknown>;
  captureCredential?(): () => boolean;
  /** GET the scope's saved Discuss record for `channelId`; spends no model call. */
  catchupRecord(channelId: string, scope: DiscussScope): Promise<unknown>;
  /** POST one follow-up for `channelId`; answers the appended turns as `unknown`. */
  catchupFollowup(channelId: string, scope: DiscussScope, text: string): Promise<unknown>;
  /** POST one incremental Update for `channelId` (`#1388` landing 2); answers the merged summary. */
  catchupUpdate?(channelId: string, scope: DiscussScope): Promise<unknown>;
  /** POST one fresh New summary for `channelId` (`#2073`); answers the fresh summary. */
  catchupNewSummary?(channelId: string, scope: DiscussScope): Promise<unknown>;
  /**
   * `#1388` landing 1. Whether message `id` is read NOW, from the page's read
   * set; absent, nothing is ever struck. Read on every strike recompute.
   */
  isReadNow?(id: string): boolean;
  /**
   * `#2265`. Whether message `id` was deleted upstream, as far as the page
   * was told (its removal record). A deleted cited message counts as done
   * for the strike, and its citation links are marked deleted.
   */
  isDeletedNow?(id: string): boolean;
  /** `#3225`. Whether a held message is the owner's own. */
  isOwnNow?(id: string): boolean;
  /** Whether a bare Enter sends (the reader's "Enter to send"), for the composer keys. */
  enterSends?(): boolean;
  /** `#1840`: the follow-up box's words as typed, for cross-device sync. */
  onFollowupTyped?(text: string, scope: DiscussScope): void;
  /** `#1840`: a follow-up went out; its synced draft is done. `text` is what was sent, so words typed since aren't taken with it. */
  onFollowupCleared?(scope: DiscussScope, text: string): void;
  /** `#1840`: the panel opened on a scope; offer its synced draft. */
  onDiscussOpened?(scope: DiscussScope): void;
  /** A request started or settled, so the page can disable its entry points too. */
  onBusy?(busy: boolean): unknown;
  /** The chat service `channelId` is read through, for a footer's jump refs. */
  serviceName(channelId: string): string;
  /** Jump to the message a footer link names. */
  onJump(ref: MessageLinkRef): unknown;
  /**
   * `#1395 discuss-scope-binding`. Route one citation tap from the answer:
   * the ref it names and whether the server marked it out-of-scope
   * (`scope=out` in its address). When present, `answerTap` — the single
   * tap-routing function — hands every citation here and the view decides
   * (binding.ts) whether the panel stays; absent, citations jump as before.
   */
  onLinkTap?(ref: MessageLinkRef, outOfScope: boolean): unknown;
  /**
   * Mark messages read / put them back, through the page's Done acts: those own the
   * ≤1000-id batching (`writeInBatches`), so the panel hands over the whole list.
   */
  dismissMessages(body: { messages: readonly string[] }): Promise<unknown>;
  restoreMessages(ids: readonly string[]): Promise<unknown>;
  showError?(text: string): unknown;
  setStatus?(text: string): unknown;
  /**
   * `#1344 discuss-panel-resize`. The layout choices kept on this device, handed in where
   * the page keeps them (the device settings, as the two-column splitter is handed its
   * split); absent in a host that keeps nothing, where the wider default stands for the
   * session. Every one is read on use, and a refused keep leaves the choice standing
   * until a reload.
   */
  storedWidth?(): number;
  keepWidth?(px: number): void;
  /** A width this page will apply: the device setting's clamp, handed in. */
  clampWidth?(value: unknown): number;
  /** The width a double-click (and no choice yet) restores. */
  defaultWidth?: number;
  /** `#1552`. The docked pane's height (viewport %), as last left on this device. */
  storedDockedHeight?(): number;
  keepDockedHeight?(pct: number): void;
  /** A docked height this page will apply: the device setting's clamp, handed in. */
  clampDockedHeight?(value: unknown): number;
  /** The docked height a double-click (and no choice yet) restores. */
  defaultDockedHeight?: number;
  /** Whether the phone sheet stands at full height, as last left on this device. */
  storedSheetFull?(): boolean;
  keepSheetFull?(full: boolean): void;
  /** `#1354 discuss-layout-modes`. The panel's layout mode, as last left on this device. */
  storedMode?(): DiscussLayoutMode;
  keepMode?(mode: DiscussLayoutMode): void;
  /**
   * `#2263 vibe-talk-discuss-split-pane`. The timeline pane's kept height (CSS px; null is
   * the stylesheet's default share) and whether the reader collapsed it (null: no choice yet,
   * the panel's default stands), as last left on this device. Absent in a host that keeps
   * nothing, where the choices last the session.
   */
  storedTimelineHeight?(): number | null;
  keepTimelineHeight?(px: number | null): void;
  storedTimelineCollapsed?(): boolean | null;
  keepTimelineCollapsed?(collapsed: boolean | null): void;
  /**
   * `#1497 discuss-fold-state-persist`. The one kept fold entry on this device
   * and its keep, handed in where the page keeps them (the device settings, as
   * the layout choices are); absent in a host that keeps nothing, where folds
   * then last only while the answer stands. Read on use.
   */
  storedFolds?(): DiscussFoldState | null;
  keepFolds?(state: DiscussFoldState): void;
  /**
   * `#1842 vibe-talk-discuss-default-bound-since-last-summary`. The covered
   * ranges kept per scope on this device (keyed by the panel's scope key),
   * so a scope's default bound survives a refresh; absent, coverage lasts
   * only while the panel stands.
   */
  storedCoverage?(key: string): DiscussCoverage | null;
  keepCoverage?(key: string, coverage: DiscussCoverage): void;
  /**
   * `#1821 vibe-talk-discuss-state-persists`. Openness changed through the one
   * `setOpen`, so the page can keep it on the device; absent, nothing is kept.
   */
  onOpenChange?(open: boolean): unknown;
  /**
   * `#1501 discuss-read-aloud-parity`. Read one summary aloud through the
   * page's shared read-aloud owner, as the Documents reader does (`#1039`):
   * one call for the whole summary, its blocks as `texts`, an optional
   * from-block for a tap, and the owner's block report for the light.
   * Absent in a host with no owner, where Read and tap-to-read stay inert.
   */
  readDocument?(doc: {
    key: string;
    title?: string;
    texts: readonly string[];
    kinds?: readonly string[];
    onReadingBlock?: (block: number | null, element?: number | null) => unknown;
  }, from?: { part: number; block: number | null }): unknown;
  /** Stop the reading of summary `key`, where that summary's is the one playing; no other. */
  stopSpeaking?(key: string): unknown;
  /** `#1524 discuss-bound-hours-control`. Now, for the hours end of the bound; injected in tests. */
  now?(): number;
  /** `#3202`: timers for a pending preview's capped backoff; absent, no retry is timed. */
  clock?: ClockPort;
}

/**
 * `#1497 discuss-fold-state-persist`. The folds kept for one saved summary:
 * its record (scope plus summary generation) and the open sections' keys.
 * One entry only — a keep for a new summary replaces it whole.
 */
export interface DiscussFoldState {
  record: string;
  open: string[];
}

/** `#1842`. One covered range of one scope: message times [start, end]. */
export interface DiscussCoverageRange {
  start: number;
  end: number;
}

/** `#1842`. The ranges one scope's summaries have covered, oldest first. */
export interface DiscussCoverage {
  ranges: DiscussCoverageRange[];
}

/**
 * `#1843 vibe-talk-discuss-uncovered-messages-line`: what no summary in a
 * scope covered — the unread messages at or after the first covered range's
 * start that fall in no covered range; null where the scope has no summary
 * yet or nothing was missed.
 */
export function uncoveredInScope(
  unread: readonly CatchupUnreadRef[],
  coverage: DiscussCoverage,
): { ids: string[]; firstStartMs: number; firstMissedMs: number } | null {
  if (coverage.ranges.length === 0) return null;
  const firstStartMs = Math.min(...coverage.ranges.map((range) => range.start));
  const missed = unread.filter((ref) => ref.at_ms !== null && ref.at_ms >= firstStartMs
    && !coverage.ranges.some((range) => (ref.at_ms as number) >= range.start && (ref.at_ms as number) <= range.end));
  if (missed.length === 0) return null;
  const firstMissed = missed[0] as CatchupUnreadRef;
  return { ids: missed.map((ref) => ref.id), firstStartMs, firstMissedMs: firstMissed.at_ms as number };
}

/**
 * `#1501 discuss-read-aloud-parity`. The shared owner's key for one saved
 * summary: its record identity (`#1497`, scope plus `created_ms`), named as
 * a Discuss read so a stop can scope to it alone.
 */
export function discussReadKey(scope: DiscussScope, createdMs: number): string {
  return `discuss:${scope.channelId}|${scope.threadId ?? ""}|${createdMs}`;
}

/** `#1354 discuss-layout-modes`. How the panel stands: the resizable overlay, a docked
 * column beside the list, or maximized over the main area. */
export type DiscussLayoutMode = "overlay" | "docked" | "maximized";

/** The panel, once created. */
export interface DiscussPanel {
  /** Wire the panel's own controls (close, retry, the mark buttons); idempotent. */
  mount(): { unmount(): void };
  /** Show the panel for `scope` and read its preview; no model is asked. */
  openWith(scope: DiscussScope): void;
  /** `#1811`. Re-aim an open panel at `scope`: fresh preview and record, no model call. */
  rescope(scope: DiscussScope): void;
  /** Hide the panel; a late answer for it is then ignored. */
  close(): void;
  isOpen(): boolean;
  /** Rewrite the scope line; nothing else moves. */
  setScopeLabel(label: string): void;
  /** `#1811`. Rewrite scope line and panel title from one scope. */
  setScope(scope: DiscussScope): void;
  /** Forget any answer still on its way (the scope changed under it). */
  invalidate(): void;
  /**
   * `#1395 discuss-scope-binding`. The answer on screen and its scope, for a
   * history entry or a same-scope reopen; null before any answer lands.
   */
  snapshot(): { scope: DiscussScope; answer: CatchupAnswer } | null;
  /**
   * `#1395 discuss-scope-binding`. Show `answer` for `scope` again with no
   * fetch at all — no preview, no model call (Back-restore, same-scope
   * reopen). The `#1345` record restore supersedes this where it exists.
   */
  restoreAnswer(scope: DiscussScope, answer: CatchupAnswer): void;
  /** `#1344`. The overlay width in force, in CSS pixels (the wider default until dragged). */
  width(): number;
  /** `#1344`. Put a width on the panel and keep it on the device. */
  setWidth(px: unknown): void;
  /** `#1552`. The docked pane's height in force, a viewport percentage. */
  dockedHeight(): number;
  /** `#1552`. Put a docked height on the pane and keep it on the device. */
  setDockedHeight(pct: unknown): void;
  /** `#1344`. Whether the phone sheet stands at full height. */
  sheetFull(): boolean;
  /** `#1344`. Stand the phone sheet at full or half height and keep the choice. */
  setSheetFull(full: boolean): void;
  /** `#1354`. The layout mode in force. */
  mode(): DiscussLayoutMode;
  /** `#1354`. Stand the panel in `mode` and keep the choice on the device. */
  setMode(mode: DiscussLayoutMode): void;
  /**
   * `#1586 discuss-full-drops-to-half-on-link`. Leave full screen so a
   * linked message can land in the list: a full phone sheet stands at
   * half (its kept docked height untouched), a maximized desk panel
   * returns to the mode it was maximized from. Kept on the device like
   * the full-screen toggle keeps it, so the maximize button stands it
   * full again. A no-op at partial or closed.
   */
  dropToPartialForLink(): void;
  /**
   * `#1388` landing 1. Restate the strike from the read set now (a mark
   * landed elsewhere). `#2265`: with `ids`, only the bullets (current and
   * earlier summaries) citing them; without, only those citing an id whose
   * state moved since it was last styled.
   */
  refreshStrikes(ids?: readonly string[]): void;
  /**
   * `#1531 discuss-top-bar-slim-fixed`. Read the summary on screen aloud
   * whole, through the shared owner (the bottom toolbar's Read path).
   * True when a summary was handed to the owner (or its read already
   * stands); false when the panel is closed or has no summary yet.
   */
  readSummary(): boolean;
  /**
   * The credential is gone (`#3469` review): the scope, every answer
   * and timeline, the preview and its bound, and the follow-up box go,
   * in memory and on screen, and no late answer draws or announces
   * anything. Coverage, folds and the whole layout are the reader's
   * own device state, so the device keeps them and only this panel's
   * copies go; the search words they typed stand too. Nothing is read
   * again.
   */
  forget(): void;
}

/** Why Discuss cannot work on a deployment with no direct LLM summarizer, said once. */
export const DISCUSS_UNAVAILABLE_HINT = "Discuss is unavailable: no summarizer is configured (run 'vibe-talk status' or 'vibe-talk login')";

/** Why Discuss cannot work when the AI gateway refuses this server's agent identity (`#2964`). */
export const DISCUSS_GATEWAY_HINT = "Discuss is unavailable: the AI gateway refused this server's agent identity";

/** Why Discuss cannot work when the summarizer itself refuses the request (`#2964`). */
export const DISCUSS_REFUSED_HINT = "Discuss is unavailable: the summarizer refused the request";

/** Why one Discuss attempt failed when the summarizer could not be reached (`#2964`). */
export const DISCUSS_UNREACHABLE_HINT = "Discuss is unavailable: the summarizer could not be reached";

/** Why one Discuss attempt failed when the summarizer's answer could not be used (`#2964`). */
export const DISCUSS_UNUSABLE_HINT = "Discuss is unavailable: the summarizer's answer could not be used";

/** Why Discuss cannot work over Documents (`#1812`): its scope is the channel or thread on screen. */
export const DISCUSS_DOCUMENTS_HINT = "Discuss is not available in Documents";

/** `#2301 vibe-talk-ui-review-findings-11-26` item 9: why a cut-short window covers the newest part only (`#1875`), behind the status's (i). */
export const DISCUSS_NEWEST_ONLY_DETAIL = "Older messages weren't fetched, so this covers the newest part only — summarize again later to include more of them.";

/** A summarizer failure's honest words, and whether it stands until something changes. */
export interface DiscussRefusal {
  readonly hint: string;
  /** True when the refusal will still be true on a retry, so none is offered. */
  readonly standing: boolean;
}

/**
 * What a catch-up failure means, by the server's stable code and its own detail
 * (`#2964`): no summarizer configured, the AI gateway refusing this server's agent
 * identity, the summarizer refusing the request, or one attempt failing to reach
 * it or to use its answer. Null for a failure that is none of those (a bad
 * request, a dropped connection): the caller says its own words. The detail
 * classes are the server's own sentences (`summarize` `SummaryError`'s Display:
 * the gateway-identity sentence, "the summariser could not be reached", "the
 * summariser answered with something this server cannot use"); the codes are the
 * stable half, so a reworded detail still lands in its class by code where the
 * code alone decides it.
 */
export function discussRefusal(error: unknown): DiscussRefusal | null {
  if (typeof error !== "object" || error === null) return null;
  const record = error as { status?: unknown; code?: unknown; message?: unknown; detail?: unknown };
  const code = typeof record.code === "string" ? record.code : "";
  const message = typeof record.message === "string" ? record.message : "";
  const detail = typeof record.detail === "string" && record.detail !== ""
    ? record.detail
    : message.replace(/^HTTP \d+ [^:]+: /, "");
  const identityRefused = /agent identity|agentic identity/i.test(detail);
  if (code === "discuss_not_available_on_this_backend" || code === "summarizer_not_configured"
    || detail.includes("summarizer_not_configured") || message.includes("summarizer_not_configured")) {
    return { hint: DISCUSS_UNAVAILABLE_HINT, standing: true };
  }
  if (code === "summarizer_refused") {
    return { hint: identityRefused ? DISCUSS_GATEWAY_HINT : DISCUSS_REFUSED_HINT, standing: true };
  }
  if (code === "summarizer_error") {
    return detail.includes("cannot use")
      ? { hint: DISCUSS_UNUSABLE_HINT, standing: false }
      : { hint: DISCUSS_UNREACHABLE_HINT, standing: false };
  }
  // An answer with no code (an older server): a 503 naming the summarizer is a
  // standing refusal, its identity class read from the words as above.
  if (record.status === 503 && message.includes("summarizer")) {
    return { hint: identityRefused ? DISCUSS_GATEWAY_HINT : DISCUSS_UNAVAILABLE_HINT, standing: true };
  }
  return null;
}

/**
 * Whether a catch-up failure stands until the deployment changes (no summarizer,
 * a refused identity or request), as opposed to one attempt going wrong: the
 * refusal will still be true on a retry, so none is offered.
 */
export function isDiscussUnavailable(error: unknown): boolean {
  return discussRefusal(error)?.standing === true;
}

function numberOrNull(value: unknown): number | null {
  return typeof value === "number" && Number.isFinite(value) ? value : null;
}

function stringsOf(value: unknown): string[] {
  if (!Array.isArray(value)) return [];
  return value.filter((entry): entry is string => typeof entry === "string");
}

/**
 * One window as the panel reports it, from whichever body carried it — a fresh
 * answer, a saved record, a preview. One reader for the three (`#3469` review):
 * they narrowed the window a copy apiece, and every copy dropped
 * `system_hidden`, so Discuss and the Daily summary both left infrastructure
 * out without saying how much. The server counts it inside the request's
 * bounds precisely so the panel can say that instead of looking like a
 * quieter channel than it was.
 */
function asCatchupWindow(rawWindow: Record<string, unknown> | null): CatchupWindow | null {
  if (rawWindow === null) return null;
  return {
    count: numberOrNull(rawWindow.count) ?? 0,
    unread_count: numberOrNull(rawWindow.unread_count) ?? 0,
    read_count: numberOrNull(rawWindow.read_count)
      ?? Math.max(0, (numberOrNull(rawWindow.count) ?? 0) - (numberOrNull(rawWindow.unread_count) ?? 0)),
    noise_hidden: numberOrNull(rawWindow.noise_hidden) ?? 0,
    system_hidden: numberOrNull(rawWindow.system_hidden) ?? 0,
    truncated: rawWindow.truncated === true,
    fetch_blocked: rawWindow.fetch_blocked === true,
  };
}

/** What a window left out of this server's own traffic, or "" where it left none (`#3469`). */
function systemLeftOut(window: CatchupWindow | null): string {
  const system = window?.system_hidden ?? 0;
  return system > 0 ? `${system} system message${system === 1 ? "" : "s"} left out` : "";
}

/** Narrow an answer body to the fields the panel reads; an empty answer for any other shape. */
export function asCatchupAnswer(value: unknown): CatchupAnswer {
  const empty: CatchupAnswer = { window: null, unread_ids: [], markable_ids: [], cited_ids: [], fresh_ids: [], footer_links: [], text: "", text_html: "", unknown_terms: [], stamp: null };
  if (typeof value !== "object" || value === null) return empty;
  const record = value as Record<string, unknown>;
  const rawWindow = typeof record.window === "object" && record.window !== null ? (record.window as Record<string, unknown>) : null;
  const rawStamp = typeof record.stamp === "object" && record.stamp !== null ? (record.stamp as Record<string, unknown>) : null;
  const links: CatchupFooterLink[] = [];
  if (Array.isArray(record.footer_links)) {
    for (const entry of record.footer_links) {
      if (typeof entry !== "object" || entry === null) continue;
      const link = entry as Record<string, unknown>;
      if (typeof link.id !== "string" || link.id === "") continue;
      links.push({
        id: link.id,
        label: typeof link.label === "string" ? link.label : link.id,
        thread_id: typeof link.thread_id === "string" ? link.thread_id : null,
      });
    }
  }
  return {
    window: asCatchupWindow(rawWindow),
    unread_ids: stringsOf(record.unread_ids),
    markable_ids: stringsOf(record.markable_ids),
    cited_ids: stringsOf(record.cited_ids),
    fresh_ids: stringsOf(record.fresh_ids),
    footer_links: links,
    text: typeof record.text === "string" ? record.text : "",
    text_html: typeof record.text_html === "string" ? record.text_html : "",
    unknown_terms: stringsOf(record.unknown_terms),
    backend: typeof record.backend === "string" ? record.backend : undefined,
    dialect: typeof record.dialect === "string" ? record.dialect : undefined,
    model: typeof record.model === "string" ? record.model : undefined,
    stamp: rawStamp === null ? null : {
      context_ms: numberOrNull(rawStamp.context_ms) ?? 0,
      model_ms: numberOrNull(rawStamp.model_ms) ?? 0,
      first_token_ms: numberOrNull(rawStamp.first_token_ms),
      total_ms: numberOrNull(rawStamp.total_ms) ?? 0,
      input_tokens: numberOrNull(rawStamp.input_tokens),
      output_tokens: numberOrNull(rawStamp.output_tokens),
      input_chars: numberOrNull(rawStamp.input_chars) ?? 0,
      output_chars: numberOrNull(rawStamp.output_chars) ?? 0,
      unknown_term_count: numberOrNull(rawStamp.unknown_term_count) ?? 0,
    },
  };
}

/** One timeline entry under a saved summary, narrowed for drawing. */
export type DiscussEntryShape =
  | { kind: "turn"; speaker: string; text: string; text_html: string; at_ms: number }
  | { kind: "summary"; answer: CatchupAnswer; created_ms: number };

/** A saved Discuss record, narrowed to what reopening draws. */
export interface CatchupRecordShape {
  exists: boolean;
  summary: CatchupAnswer | null;
  created_ms: number;
  timeline: DiscussEntryShape[];
  staleness: { new_unread: number; marked_read: number } | null;
}

/** Narrow one saved summary (record fields) to an answer the panel draws. */
function asSavedAnswer(value: unknown): { answer: CatchupAnswer; created_ms: number } | null {
  if (typeof value !== "object" || value === null) return null;
  const record = value as Record<string, unknown>;
  const rawWindow = typeof record.window === "object" && record.window !== null ? (record.window as Record<string, unknown>) : null;
  const links: CatchupFooterLink[] = [];
  if (Array.isArray(record.footer_links)) {
    for (const entry of record.footer_links) {
      if (typeof entry !== "object" || entry === null) continue;
      const link = entry as Record<string, unknown>;
      if (typeof link.id !== "string" || link.id === "") continue;
      links.push({
        id: link.id,
        label: typeof link.label === "string" ? link.label : link.id,
        thread_id: typeof link.thread_id === "string" ? link.thread_id : null,
      });
    }
  }
  const rawStamp = typeof record.stamp === "object" && record.stamp !== null ? (record.stamp as Record<string, unknown>) : null;
  return {
    answer: {
      window: asCatchupWindow(rawWindow),
      unread_ids: stringsOf(record.covered_ids),
      markable_ids: stringsOf(record.markable_ids),
      footer_links: links,
      cited_ids: stringsOf(record.cited_ids),
      fresh_ids: stringsOf(record.fresh_ids),
      text: typeof record.text === "string" ? record.text : "",
      text_html: typeof record.text_html === "string" ? record.text_html : "",
      unknown_terms: stringsOf(record.unknown_terms),
      backend: typeof record.backend === "string" ? record.backend : undefined,
      dialect: typeof record.dialect === "string" ? record.dialect : undefined,
      model: typeof record.model === "string" ? record.model : undefined,
      daily: record.view === "daily",
      stamp: rawStamp === null ? null : {
        context_ms: numberOrNull(rawStamp.context_ms) ?? 0,
        model_ms: numberOrNull(rawStamp.model_ms) ?? 0,
        first_token_ms: numberOrNull(rawStamp.first_token_ms),
        total_ms: numberOrNull(rawStamp.total_ms) ?? 0,
        input_tokens: numberOrNull(rawStamp.input_tokens),
        output_tokens: numberOrNull(rawStamp.output_tokens),
        input_chars: numberOrNull(rawStamp.input_chars) ?? 0,
        output_chars: numberOrNull(rawStamp.output_chars) ?? 0,
        unknown_term_count: numberOrNull(rawStamp.unknown_term_count) ?? 0,
      },
    },
    created_ms: numberOrNull(record.created_ms) ?? 0,
  };
}

/** Narrow a record body to what reopening draws. */
export function asCatchupRecord(value: unknown): CatchupRecordShape {
  const empty: CatchupRecordShape = { exists: false, summary: null, created_ms: 0, timeline: [], staleness: null };
  if (typeof value !== "object" || value === null) return empty;
  const record = value as Record<string, unknown>;
  const saved = asSavedAnswer(record.current_summary);
  const timeline: DiscussEntryShape[] = [];
  if (Array.isArray(record.timeline)) {
    for (const entry of record.timeline) {
      if (typeof entry !== "object" || entry === null) continue;
      const item = entry as Record<string, unknown>;
      if (item.kind === "summary") {
        const old = asSavedAnswer(item.summary);
        if (old !== null) timeline.push({ kind: "summary", answer: old.answer, created_ms: old.created_ms });
      } else if (item.kind === "turn" && typeof item.turn === "object" && item.turn !== null) {
        const turn = item.turn as Record<string, unknown>;
        timeline.push({
          kind: "turn",
          speaker: typeof turn.speaker === "string" ? turn.speaker : "agent",
          text: typeof turn.text === "string" ? turn.text : "",
          text_html: typeof turn.text_html === "string" ? turn.text_html : "",
          at_ms: numberOrNull(turn.at_ms) ?? 0,
        });
      }
    }
  }
  const rawStale = typeof record.staleness === "object" && record.staleness !== null ? (record.staleness as Record<string, unknown>) : null;
  return {
    exists: record.exists === true,
    summary: saved?.answer ?? null,
    created_ms: saved?.created_ms ?? 0,
    timeline,
    staleness: rawStale === null ? null : {
      new_unread: numberOrNull(rawStale.new_unread) ?? 0,
      marked_read: numberOrNull(rawStale.marked_read) ?? 0,
    },
  };
}

/** Narrow a preview body to the unread set the bound chooses over. */
export function asCatchupPreview(value: unknown): CatchupPreview {
  const empty: CatchupPreview = { window: null, unread: [] };
  if (typeof value !== "object" || value === null) return empty;
  const record = value as Record<string, unknown>;
  const rawWindow = typeof record.window === "object" && record.window !== null ? (record.window as Record<string, unknown>) : null;
  const unread: CatchupUnreadRef[] = [];
  if (Array.isArray(record.unread)) {
    for (const entry of record.unread) {
      if (typeof entry !== "object" || entry === null) continue;
      const ref = entry as Record<string, unknown>;
      if (typeof ref.id !== "string" || ref.id === "") continue;
      unread.push({
        id: ref.id,
        at_ms: numberOrNull(ref.at_ms),
        label: typeof ref.label === "string" ? ref.label : ref.id,
      });
    }
  }
  return {
    window: asCatchupWindow(rawWindow),
    unread,
    fetch_pending: record.fetch_pending === true,
  };
}

/** The local "HH:MM" of an instant, for the bound's time end. */
export function hhmm(atMs: number): string {
  const date = new Date(atMs);
  const pad = (part: number): string => String(part).padStart(2, "0");
  return `${pad(date.getHours())}:${pad(date.getMinutes())}`;
}

/** The fixed English day names, as `dayLabel` (present/time) keeps them. */
const SUMMARY_MONTHS = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
const SUMMARY_WEEKDAYS = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
/** The most days back a label names by weekday alone, as the rows do (`#729`). */
const SUMMARY_WEEKDAY_DAYS = 6;

/** Calendar days from `at`'s day to `now`'s, from the local fields (a clock-change day is one day). */
function summaryDaysBefore(at: Date, now: Date): number {
  const day = (when: Date): number => Date.UTC(when.getFullYear(), when.getMonth(), when.getDate());
  return Math.round((day(now) - day(at)) / 86_400_000);
}

/**
 * `#1787`. When a summary was made, as its label says it: the message rows'
 * rule (`#729`) — today's is the time alone, one to six days back adds the
 * weekday, anything older names the month and day (and the year when it is
 * not this year) — in the locale time the rows show. Kept here, not imported
 * from present/time: this package may not import it (`web/architecture.mjs`),
 * as `hhmm` above is kept here too. "Nov 16, 3:42 PM", never a bare time of
 * day a previous day's summary could hide behind.
 */
export function summaryTimeLabel(createdMs: number, nowMs: number): string {
  const at = new Date(createdMs);
  const time = at.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
  const days = summaryDaysBefore(at, new Date(nowMs));
  if (days === 0) return time;
  if (days >= 1 && days <= SUMMARY_WEEKDAY_DAYS) return `${SUMMARY_WEEKDAYS[at.getDay()]} ${time}`;
  const year = at.getFullYear() === new Date(nowMs).getFullYear() ? "" : `, ${at.getFullYear()}`;
  return `${SUMMARY_MONTHS[at.getMonth()]} ${at.getDate()}${year}, ${time}`;
}

/** `#2136 vibe-talk-discuss-summary-search`. The words of a summary search: whitespace split, folded lower. */
export function summarySearchWords(query: string): string[] {
  return query.toLowerCase().split(/\s+/).map((word) => word.trim()).filter((word) => word !== "");
}

/** `#2136`. Whether `text` holds every word (case-insensitive substring, the unified read rule). */
export function summarySearchMatches(text: string, words: readonly string[]): boolean {
  if (words.length === 0) return false;
  const folded = text.toLowerCase();
  return words.every((word) => folded.includes(word));
}

/** One summary row for search: its topic heading and its rendered row. */
export interface SummarySearchRow {
  heading: string;
  /** A clone of the row's rendered element (its citation anchors intact); null draws `text`. */
  row: unknown;
  text: string;
}

/**
 * `#2136`. The rows of one summary: every bullet (`li`) and stray paragraph,
 * each under the nearest heading before it. Headings themselves are not rows.
 */
export function summarySearchRows(answer: CatchupAnswer): SummarySearchRow[] {
  const rows: SummarySearchRow[] = [];
  if (answer.text_html !== "") {
    const host = document.createElement("div");
    insertSanitizedHtml(host, answer.text_html);
    let heading = "";
    const walk = (node: HTMLElement): void => {
      for (const kid of Array.from(node.children ?? [])) {
        const el = kid as HTMLElement;
        const tag = String(el.tagName ?? "").toLowerCase();
        if (/^h[1-6]$/.test(tag)) {
          heading = String(el.textContent ?? "").replace(/\s+/g, " ").trim();
          continue;
        }
        if (tag === "li" || tag === "p") {
          rows.push({ heading, row: el.cloneNode(true), text: String(el.textContent ?? "") });
          continue;
        }
        walk(el);
      }
    };
    walk(host);
    return rows;
  }
  let heading = "";
  for (const line of answer.text.split("\n")) {
    const trimmed = line.trim();
    if (trimmed === "") continue;
    const head = /^#{1,6}\s+(.*)$/.exec(trimmed);
    if (head !== null) {
      heading = (head[1] ?? "").trim();
      continue;
    }
    const text = trimmed.replace(/^[-*]\s+/, "");
    rows.push({ heading, row: null, text });
  }
  return rows;
}

/** One hit of a summary search: which summary, which topic, and the row itself. */
export interface SummarySearchHit extends SummarySearchRow {
  place: string;
}

/**
 * `#2136`. Every row of `sources` (current first, then earlier summaries)
 * holding all the query's words, as one flat list.
 */
export function summarySearchHits(
  sources: readonly { place: string; answer: CatchupAnswer }[],
  query: string,
): SummarySearchHit[] {
  const words = summarySearchWords(query);
  if (words.length === 0) return [];
  const hits: SummarySearchHit[] = [];
  for (const source of sources) {
    for (const row of summarySearchRows(source.answer)) {
      if (summarySearchMatches(row.text, words)) hits.push({ ...row, place: source.place });
    }
  }
  return hits;
}

/**
 * The bound for "last `n` unread": how many, and the instant the POST bounds at
 * (the Nth-newest unread's own time, so the server covers exactly those N).
 */
export function boundForCount(unread: readonly CatchupUnreadRef[], n: number): { count: number; sinceMs: number | null } {
  if (unread.length === 0) return { count: 0, sinceMs: null };
  const count = Math.min(Math.max(Math.trunc(n) || 1, 1), unread.length);
  return { count, sinceMs: unread.at(-count)?.at_ms ?? null };
}

/** One hour in milliseconds, for the bound's hours end (`#1524`). */
export const HOUR_MS = 3_600_000;

/**
 * `#1524 discuss-bound-hours-control`. Whole hours from `sinceMs` to `nowMs`,
 * rounded up, at least 1: K is how far back the bound reaches, stated coarsely
 * enough that a small clock move never makes it jitter.
 */
export function hoursSinceStart(sinceMs: number | null, nowMs: number): number {
  if (sinceMs === null || !Number.isFinite(sinceMs) || !Number.isFinite(nowMs)) return 1;
  return Math.max(1, Math.ceil((nowMs - sinceMs) / HOUR_MS));
}

/**
 * `#1817 vibe-talk-summarize-inputs-free-typing`. Hours from `sinceMs` to
 * `nowMs`, floored to one decimal place (6.81 -> 6.8): the dependent-hours
 * display when the count end owns the bound. Never rounded up, so a typed
 * count never pushes the hours past the message it actually reaches.
 */
export function hoursFloor1(sinceMs: number | null, nowMs: number): number {
  if (sinceMs === null || !Number.isFinite(sinceMs) || !Number.isFinite(nowMs)) return 0;
  const raw = (nowMs - sinceMs) / HOUR_MS;
  if (!Number.isFinite(raw) || raw <= 0) return 0;
  return Math.floor(raw * 10) / 10;
}

/** The dependent-hours text: floored to one decimal, always one decimal shown. */
export function formatHoursFloor1(sinceMs: number | null, nowMs: number): string {
  return hoursFloor1(sinceMs, nowMs).toFixed(1);
}

/**
 * `#2244 vibe-talk-discuss-hours-field-scale`: past two days the bound reads in days, so a channel
 * whose oldest unread is weeks or years old never shows "1008.0" (or "37920.6") hours in a field
 * sized for a few digits.
 */
export const BOUND_DAYS_FROM_HOURS = 48;

/** The unit the bound's field shows: hours, or days past `BOUND_DAYS_FROM_HOURS`. */
export type BoundUnit = "hours" | "days";

/** `#2244`: the unit for a bound `hours` long. */
export function boundUnitFor(hours: number): BoundUnit {
  return Number.isFinite(hours) && hours >= BOUND_DAYS_FROM_HOURS ? "days" : "hours";
}

/** `#2244`: hours in one `unit`. */
export function hoursPerUnit(unit: BoundUnit): number {
  return unit === "days" ? 24 : 1;
}

/**
 * `#2244`: the dependent bound's text and unit, from `sinceMs` to `nowMs`. Under two days it is
 * `formatHoursFloor1` in hours, as before. Past that, days: floored to one decimal under ten days
 * ("2.5"), whole from ten ("41", "417"), since a tenth means nothing at that scale. Never rounded
 * up (`#1817`: the bound never reaches past the message it stands for).
 */
export function formatBound(sinceMs: number | null, nowMs: number): { text: string; unit: BoundUnit } {
  const hours = hoursFloor1(sinceMs, nowMs);
  if (boundUnitFor(hours) === "hours") return { text: hours.toFixed(1), unit: "hours" };
  const raw = sinceMs === null ? 0 : (nowMs - sinceMs) / (24 * HOUR_MS);
  const days = raw < 10 ? (Math.floor(raw * 10) / 10).toFixed(1) : String(Math.floor(raw));
  return { text: days, unit: "days" };
}

/** How many unread fall at/after `nowMs - hours` (unknown times count as in). */
export function countForHours(unread: readonly CatchupUnreadRef[], hours: number, nowMs: number): number {
  // `#1817`: hours are a free variable as typed (fractions included); no
  // whole-hour truncation and no minimum of 1.
  const typed = Number(hours);
  const start = nowMs - (Number.isFinite(typed) && typed > 0 ? typed : 0) * HOUR_MS;
  let count = 0;
  for (const ref of unread) if (ref.at_ms === null || ref.at_ms >= start) count += 1;
  return count;
}

/**
 * The bound for "last `hours` hours" (`#1817`): the start is `now - K hours`
 * exactly as typed. K is a completely free variable: it is never restated,
 * clamped to the oldest unread, or forced to cover at least one message —
 * a window with no unread in it is a valid bound whose count is 0.
 */
export function boundForHours(
  unread: readonly CatchupUnreadRef[],
  hours: number,
  nowMs: number,
): { count: number; sinceMs: number | null; hours: number } {
  const typed = Number(hours);
  const wanted = Number.isFinite(typed) && typed > 0 ? typed : 1;
  if (unread.length === 0) return { count: 0, sinceMs: null, hours: wanted };
  const start = nowMs - wanted * HOUR_MS;
  return { count: countForHours(unread, wanted, nowMs), sinceMs: start, hours: wanted };
}

/** How many unread a "since HH:MM" covers: those whose local time-of-day is at/after it. */
export function countSince(unread: readonly CatchupUnreadRef[], time: string): number {
  const match = /^(\d{1,2}):(\d{2})$/.exec(time.trim());
  if (match === null) return unread.length;
  const wanted = Number(match[1]) * 60 + Number(match[2]);
  let count = 0;
  for (const ref of unread) {
    if (ref.at_ms === null) {
      count += 1;
      continue;
    }
    const date = new Date(ref.at_ms);
    if (date.getHours() * 60 + date.getMinutes() >= wanted) count += 1;
  }
  return count;
}

/**
 * Short human-readable label for the subscription/backend that wrote a summary.
 *
 * `messages_api` alone doesn't name a provider (`#3457`), and this used to call
 * every one of them Anthropic, so a summary Vertex wrote whole read "Anthropic"
 * to the reader. The dialect decides now, and a record saved before the server
 * kept one says nobody recorded it rather than borrowing a provider. The old
 * hyphenated lone-backend slugs fold to the one spelling on the way in, since a
 * saved summary shouldn't change its name with the configuration it ran in.
 */
function formatBackendLabel(backend?: string, dialect?: string, model?: string): string {
  const slug = backend === "messages-api" ? "messages_api"
    : backend === "meta-gateway" ? "meta_gateway" : backend;
  const name = slug === "codex_session"
    ? "Codex"
    : slug === "claude_session"
      ? "Claude"
      : slug === "gemini_api"
        ? "Gemini"
        : slug === "meta_gateway"
          ? "Meta gateway"
          : slug === "messages_api"
            ? dialect === "anthropic" ? "Anthropic"
              : dialect === "vertex" ? "Vertex"
                : dialect ? `Messages API (${dialect})` : "Messages API (dialect unknown)"
            : slug || "";
  if (name && model) return `${name} (${model})`;
  return name || model || "";
}

/**
 * The debug line for one answer: `[Provider (model) · ]cache X ms · model Y ms · total Z ms · in A · out B`.
 * Sizes are tokens where the gateway really reported them and characters where it did
 * not, and the unit is always named, so a char count never reads as a token count.
 */
export function formatStampLine(
  stamp: CatchupStamp | null,
  source?: { backend?: string; dialect?: string; model?: string } | null,
): string {
  if (stamp === null) return "";
  const parts: string[] = [];
  const label = source ? formatBackendLabel(source.backend, source.dialect, source.model) : "";
  if (label) parts.push(label);
  parts.push(
    `cache ${Math.round(stamp.context_ms)} ms`,
    `model ${Math.round(stamp.model_ms)} ms`,
    `total ${Math.round(stamp.total_ms)} ms`,
  );
  const size = (tokens: number | null, chars: number): string => tokens !== null ? `${tokens} tokens` : `${chars} chars`;
  parts.push(`in ${size(stamp.input_tokens, stamp.input_chars)}`);
  parts.push(`out ${size(stamp.output_tokens, stamp.output_chars)}`);
  return parts.join(" · ");
}

/** A Discuss panel over the shell's `#discuss-panel`, idle until opened. */
export function createDiscussPanel(deps: DiscussPanelDependencies): DiscussPanel {
  const listening = createListening();
  // The processed links' own listeners, apart from the controls'
  // (`#3469` review): each closure holds its link and scope, so the
  // forget can drop them without unwiring the panel.
  const drawn = createListening();
  let mounted = false;
  let generation = 0;
  const capture = (): (() => boolean) => deps.captureCredential?.() ?? (() => true);
  let lastScope: DiscussScope | null = null;
  let lastAnswer: CatchupAnswer | null = null;
  // `#2265`: every drawn summary bullet, current and earlier, by cited id.
  const strikeIndex = createStrikeIndex();
  let marking = false;
  // Which mark owns the buttons (`#3469` review), and which credential
  // a read report belongs to. A mark captures no generation — closing
  // the panel shouldn't strand its flag — so it carries its own ticket,
  // which the forget moves before it frees the buttons.
  let markTicket = 0;
  let credentialEpoch = 0;
  // `#1841 vibe-talk-discuss-title-and-body-match-scope`: one Discuss state
  // per scope. The answer each scope last showed, keyed by channel plus
  // thread (main is its own scope), so switching scope restores that
  // scope's own summary and never another scope's.
  const scopeAnswers = new Map<string, { scope: DiscussScope; answer: CatchupAnswer; readCreatedMs: number }>();
  // `#2136`: the timeline last drawn, kept as data so summary search can
  // filter earlier summaries without re-reading the record.
  let searchTimeline: DiscussEntryShape[] = [];

  function scopeKeyOf(scope: DiscussScope): string {
    return `${scope.channelId}\0${scope.threadId ?? ""}`;
  }

  function stashScopeAnswer(): void {
    if (lastScope !== null && lastAnswer !== null) {
      scopeAnswers.set(scopeKeyOf(lastScope), { scope: lastScope, answer: lastAnswer, readCreatedMs });
    }
  }

  /** Blank the body for a scope with nothing of its own yet. */
  function clearScopeBody(): void {
    deps.byId("discuss-answer").textContent = "";
    deps.byId("discuss-footer").hidden = true;
    deps.byId("discuss-stamp").textContent = "";
    deps.byId("discuss-stamp").hidden = true;
    deps.byId("discuss-retry").hidden = true;
    deps.byId("discuss-stale").hidden = true;
    const terms = maybe("discuss-terms");
    if (terms) terms.hidden = true;
    const termsList = maybe("discuss-terms-list");
    if (termsList) termsList.textContent = "";
    const timeline = maybe("discuss-timeline");
    if (timeline) timeline.textContent = "";
    // `#2263`: the Latest pair and the timeline's header count are the scope's own too.
    const section = maybe("discuss-timeline-section");
    if (section) section.hidden = true;
    const count = maybe("discuss-timeline-count");
    if (count) count.textContent = "";
    const latest = maybe("discuss-latest");
    if (latest) {
      latest.textContent = "";
      latest.hidden = true;
    }
    const uncovered = maybe("discuss-uncovered");
    if (uncovered) uncovered.hidden = true;
  }

  // `#1842`: the covered ranges per scope, in memory over the device's kept
  // copy, so the next default bound starts where the last summary ended.
  const coverageByScope = new Map<string, DiscussCoverage>();

  function coverageKeyOf(scope: DiscussScope): string {
    return `${scope.channelId}:${scope.threadId ?? "main"}`;
  }

  function coverageOf(scope: DiscussScope): DiscussCoverage {
    const key = coverageKeyOf(scope);
    const held = coverageByScope.get(key);
    if (held) return held;
    let stored: DiscussCoverage = { ranges: [] };
    try {
      const raw = deps.storedCoverage?.(key) ?? null;
      if (raw && Array.isArray(raw.ranges)) {
        stored = { ranges: raw.ranges.filter((r) => r && Number.isFinite(r.start) && Number.isFinite(r.end) && r.end >= r.start) };
      }
    } catch { /* a refused read is no coverage */ }
    coverageByScope.set(key, stored);
    return stored;
  }

  function lastCoveredEnd(scope: DiscussScope): number | null {
    const cov = coverageOf(scope);
    return cov.ranges.length ? Math.max(...cov.ranges.map((r) => r.end)) : null;
  }

  /** Record one summary's covered range for its scope and keep it. */
  function recordCoverage(scope: DiscussScope, startMs: number | null, endMs: number): void {
    if (!Number.isFinite(endMs) || endMs <= 0) return;
    const cov = coverageOf(scope);
    const range = { start: startMs !== null && Number.isFinite(startMs) && startMs <= endMs ? startMs : endMs, end: endMs };
    const merged: DiscussCoverageRange[] = [];
    for (const held of [...cov.ranges, range].sort((a, b) => a.start - b.start)) {
      const last = merged.at(-1);
      if (last && held.start <= last.end) last.end = Math.max(last.end, held.end);
      else merged.push({ ...held });
    }
    cov.ranges = merged;
    try { deps.keepCoverage?.(coverageKeyOf(scope), { ranges: merged }); } catch { /* storage refused: memory holds it */ }
  }

  /** Show `scope`'s own stashed answer, or a blank body; true when shown. */
  function showStashedScope(scope: DiscussScope): boolean {
    const cached = scopeAnswers.get(scopeKeyOf(scope)) ?? null;
    lastScope = scope;
    lastAnswer = cached?.answer ?? null;
    readCreatedMs = cached?.readCreatedMs ?? 0;
    if (cached === null) {
      clearScopeBody();
      return false;
    }
    drawAnswer(cached.answer, null);
    drawTerms(cached.answer);
    drawFooter(cached.answer, scope);
    const stampLine = formatStampLine(cached.answer.stamp, cached.answer);
    deps.byId("discuss-stamp").textContent = stampLine;
    deps.byId("discuss-stamp").hidden = stampLine === "";
    deps.byId("discuss-retry").hidden = true;
    deps.byId("discuss-stale").hidden = true;
    return true;
  }
  // `#1344 discuss-panel-resize`. The layout in force, kept here rather than read back out
  // of the DOM (a drag would otherwise parse its own output on every move, as the column
  // splitter's split is kept). The stylesheet decides where each applies — the width only
  // on a desk, the sheet height only on a phone — and this code only ever sets the choice.
  // Resizing the overlay never reflows the list and never touches a scroll position: the
  // panel floats outside #scroll-area, so no reader place needs keeping here (#1251).
  const FALLBACK_DEFAULT_WIDTH = 560;
  const FALLBACK_MIN_WIDTH = 320;
  const FALLBACK_MAX_WIDTH = 960;
  let width = FALLBACK_DEFAULT_WIDTH;
  // `#1552 discuss-docked-height-drag`. The docked pane's height, a viewport
  // percentage; the stylesheet's grid row reads it as `--discuss-docked-height`.
  const FALLBACK_DEFAULT_DOCKED_HEIGHT = 50;
  const FALLBACK_MIN_DOCKED_HEIGHT = 20;
  const FALLBACK_MAX_DOCKED_HEIGHT = 85;
  let dockedHeight = FALLBACK_DEFAULT_DOCKED_HEIGHT;
  let heightDrag: { startY: number; startPct: number; moved: boolean } | null = null;
  let sheetFull = false;
  let layoutMode: DiscussLayoutMode = "overlay";
  let drag: { startX: number; startWidth: number } | null = null;
  // `#2263 vibe-talk-discuss-split-pane`: the timeline pane's size, fold and boundary,
  // and the scroll-owner helpers the timeline and Latest draws go through.
  const split = createTimelineSplit({
    maybe: (id) => maybe(id),
    storedHeight: deps.storedTimelineHeight,
    keepHeight: deps.keepTimelineHeight,
    storedCollapsed: deps.storedTimelineCollapsed,
    keepCollapsed: deps.keepTimelineCollapsed,
  });
  // `#1497 discuss-fold-state-persist`. The record the drawn summary answers
  // to (its scope and generation, `recordKeyFor`), the sections standing open
  // in it, and the last record a saved draw named — an in-session restore of
  // that same summary answers to it again. Null while a fresh Summarize's
  // answer stands before its saved record lands: all collapsed, nothing kept.
  let foldRecord: string | null = null;
  let foldOpen: ReadonlySet<string> = new Set();
  /** `#1960`: the standing Current-summary toggle's refresh, so a Terms fold change restates its label. */
  let currentToggleRefresh: (() => void) | null = null;
  let lastFoldRecord: string | null = null;
  // `#1501 discuss-read-aloud-parity`. The read standing: its key, its drawn
  // blocks' texts, and the block lit now. Generation 0 until the saved
  // record lands and names the summary's `created_ms`.
  let readCreatedMs = 0;
  let readKey: string | null = null;
  let litElement: HTMLElement | null = null;
  // `#1531`: whether this summary's read stands (started, not yet reported
  // ended), so the toolbar's Read pauses it instead of restarting it.
  let summaryReadActive = false;

  /** A saved summary's record: its scope, as the server keys it, plus its generation. */
  function recordKeyFor(scope: DiscussScope, createdMs: number): string {
    return `${scope.channelId}|${scope.threadId ?? ""}|${createdMs}`;
  }

  /** The folds kept for `record`; a stale or unknown entry is no folds. */
  function keptFoldsFor(record: string): ReadonlySet<string> {
    try {
      const state = deps.storedFolds?.() ?? null;
      if (state === null || state.record !== record) return new Set();
      return new Set(state.open.filter((key) => typeof key === "string"));
    } catch {
      return new Set();
    }
  }

  /** The block each drawn piece is, as the Documents reader walks a body. */
  const READING_BLOCK_TAGS = new Set(["p", "h1", "h2", "h3", "h4", "h5", "h6", "blockquote", "pre", "table"]);

  /**
   * `#1501`. The answer's drawn blocks in order, walked through folds and
   * lists as `documentBlocks` walks a document: a fold's heading and each
   * block under it are blocks; the collapse bar is not.
   */
  function discussBlocks(box: HTMLElement): HTMLElement[] {
    const found: HTMLElement[] = [];
    const walk = (node: Element): void => {
      for (const kid of Array.from(node.children ?? [])) {
        const el = kid as HTMLElement;
        const tag = String(el.tagName || "").toLowerCase();
        if (el.className === "discuss-collapse-bar" || String(el.className ?? "").includes("discuss-toggle-bar")) continue;
        if (tag === "li") {
          found.push(el);
          walk(el);
          continue;
        }
        if (READING_BLOCK_TAGS.has(tag)) {
          found.push(el);
          continue;
        }
        walk(el);
      }
    };
    walk(box as unknown as Element);
    return found;
  }

  /** Take the reading light off whichever block holds it. */
  function clearReadingLight(): void {
    if (litElement !== null && typeof litElement.removeAttribute === "function") {
      litElement.removeAttribute("data-reading-block");
    }
    litElement = null;
  }

  /** The owner's block report: light the block being read, kept in view. */
  function onReadingBlock(block: number | null, element?: number | null): void {
    if (block === null) {
      summaryReadActive = false;
      clearReadingLight();
      return;
    }
    let box: HTMLElement;
    try {
      box = deps.byId("discuss-answer");
    } catch {
      return;
    }
    if (!box) return;
    summaryReadActive = true;
    const blocks = discussBlocks(box);
    const named = typeof element === "number" && Number.isInteger(element) ? element : block;
    const at = block >= 0 && block < blocks.length ? block : named;
    clearReadingLight();
    if (at < 0 || at >= blocks.length) return;
    const target = blocks[at] as HTMLElement;
    target.setAttribute("data-reading-block", "current");
    litElement = target;
    // `#3433 clipped-stills`: the lit pane keeps its room, stated before the scroll that
    // needs it standing — a hidden block can't be scrolled into view.
    split.stateRoom();
    if (typeof target.scrollIntoView === "function") target.scrollIntoView({ block: "center" });
  }

  /** Stop this summary's own reading, and only its own. */
  function stopOwnReading(): void {
    summaryReadActive = false;
    if (readKey !== null) deps.stopSpeaking?.(readKey);
    clearReadingLight();
  }

  /**
   * `#1501`. Hand the summary on screen to the shared owner in one call:
   * ALL its drawn blocks (the Documents choice — folds never cut a read),
   * from `fromBlock` where a tap named one.
   */
  function readAloud(fromBlock: number | null = null): void {
    if (!deps.readDocument || lastScope === null || lastAnswer === null) return;
    let box: HTMLElement;
    try {
      box = deps.byId("discuss-answer");
    } catch {
      return;
    }
    const blocks = discussBlocks(box);
    // Kept one per drawn block, never filtered: a tap's index and the
    // light's index are the drawn blocks' own indices.
    // `#1823 vibe-talk-tts-skip-timestamps-and-auto-link-ids`: a drawn
    // block's timestamp citation (`(09:51 ↩)`, `(09:51 ↗)`) is not said,
    // as the server's speech preparation drops it (speakable.rs).
    let texts = blocks.map((el) => withoutTimestampCitations(String(el.textContent ?? "")));
    if (texts.length === 0 || texts.every((text) => text === "")) {
      texts = lastAnswer.text.split(/\n\s*\n/).map((chunk) => withoutTimestampCitations(chunk)).filter((chunk) => chunk !== "");
    }
    if (texts.length === 0) {
      deps.setStatus?.("Nothing to read yet.");
      return;
    }
    summaryReadActive = true;
    readKey = discussReadKey(lastScope, readCreatedMs);
    // `#1505`: the drawn blocks' kinds, in the owner's vocabulary, aligned
    // with `texts` so speak index and highlight index are one index.
    const kindOf = (el: HTMLElement): string => {
      const tag = String(el.tagName || "").toLowerCase();
      if (tag === "li") return "item";
      if (tag === "blockquote") return "quote";
      if (tag === "pre") return "code";
      if (tag === "table") return "table";
      return tag.startsWith("h") ? "heading" : "paragraph";
    };
    const kinds = blocks.length === texts.length ? blocks.map(kindOf) : undefined;
    // Bound to this credential (`#3469` review): the owner may still
    // hold the callback after a forget and a new summary, and a late
    // report mustn't light a summary it was never reading.
    const asked = credentialEpoch;
    const stands = capture();
    // Asked before the summary reaches the speech owner (`#3469`), not
    // only in the block report: a capture that noticed the swap ran the
    // forget, and a refused or absent token means no forget ran to
    // clear the fields above, so this undoes them itself or
    // `readSummary()` reports a read that isn't happening for good.
    if (!stands()) { summaryReadActive = false; readKey = null; return; }
    const doc = {
      key: readKey, title: lastScope.label, texts, ...(kinds ? { kinds } : {}),
      onReadingBlock: (block: number | null, element?: number | null) => {
        if (asked === credentialEpoch && stands()) onReadingBlock(block, element);
      },
    };
    void Promise.resolve(
      fromBlock === null ? deps.readDocument(doc) : deps.readDocument(doc, { part: 0, block: fromBlock }),
    ).catch(() => undefined);
  }

  /**
   * `#1531 discuss-top-bar-slim-fixed`. The bottom toolbar's Read, for the
   * summary on screen: the top bar's old one-tap whole-summary read, now
   * on the page's own reader controls (Stop and pace are the shared
   * owner's, beside it). No summary, a closed panel, this summary already
   * reading, or another read standing (its strip up) starts nothing.
   */
  function readSummary(): boolean {
    if (!isOpen() || lastScope === null || lastAnswer === null || !deps.readDocument) return false;
    if (summaryReadActive) return true;
    const steer = maybe("read-steer");
    if (steer !== null && !steer.hidden) return false;
    readAloud();
    return summaryReadActive;
  }

  /** Keep the answer box's open sections for the record they stand in. */
  function keepFoldsNow(box: HTMLElement): void {
    if (foldRecord === null) return;
    foldOpen = new Set(openSectionKeys(box as never));
    try {
      deps.keepFolds?.({ record: foldRecord, open: [...foldOpen] });
    } catch {
      // Storage refused: the folds hold until the answer is redrawn.
    }
  }

  function panel(): HTMLElement {
    return deps.byId("discuss-panel");
  }

  function maybe(id: string): HTMLElement | null {
    try {
      return deps.byId(id);
    } catch {
      return null;
    }
  }

  /** `#1811`. Name the scope in the panel title; a host without one skips it. */
  function setTitle(scope: DiscussScope): void {
    const title = maybe("discuss-title");
    if (title) title.textContent = discussTitle(scope);
  }

  function clampWidth(value: unknown): number {
    if (deps.clampWidth) return deps.clampWidth(value);
    const px = Math.round(Number(value));
    return Number.isFinite(px) ? Math.min(FALLBACK_MAX_WIDTH, Math.max(FALLBACK_MIN_WIDTH, px)) : FALLBACK_DEFAULT_WIDTH;
  }

  function defaultWidth(): number {
    return deps.defaultWidth ?? FALLBACK_DEFAULT_WIDTH;
  }

  function clampDockedHeight(value: unknown): number {
    if (deps.clampDockedHeight) return deps.clampDockedHeight(value);
    const pct = Math.round(Number(value));
    return Number.isFinite(pct)
      ? Math.min(FALLBACK_MAX_DOCKED_HEIGHT, Math.max(FALLBACK_MIN_DOCKED_HEIGHT, pct))
      : FALLBACK_DEFAULT_DOCKED_HEIGHT;
  }

  function defaultDockedHeight(): number {
    return deps.defaultDockedHeight ?? FALLBACK_DEFAULT_DOCKED_HEIGHT;
  }

  /** Snap near half and near the ends, on release only so a drag never jumps. */
  function snapDockedHeight(pct: number): number {
    const clamped = clampDockedHeight(pct);
    if (Math.abs(clamped - FALLBACK_DEFAULT_DOCKED_HEIGHT) <= 3) return FALLBACK_DEFAULT_DOCKED_HEIGHT;
    if (clamped - FALLBACK_MIN_DOCKED_HEIGHT <= 2) return FALLBACK_MIN_DOCKED_HEIGHT;
    if (FALLBACK_MAX_DOCKED_HEIGHT - clamped <= 2) return FALLBACK_MAX_DOCKED_HEIGHT;
    return clamped;
  }

  /** The viewport height a percentage is taken of; a phone's 844 where unknown. */
  function viewportHeight(): number {
    try {
      const h = document.documentElement?.clientHeight ?? 0;
      return h > 0 ? h : 844;
    } catch {
      return 844;
    }
  }

  /**
   * `#1552`. Keep/read the docked height where the page keeps nothing handed
   * in: the same device key the device setting owns, read directly, so the
   * choice still sticks across a reload. A refused store holds for the session.
   */
  const DOCKED_HEIGHT_KEY = "vibe-talk.voice.discuss-docked-height";
  function fallbackStoredDockedHeight(): number | undefined {
    if (deps.storedDockedHeight) return undefined;
    try {
      const raw = (globalThis as { localStorage?: { getItem(k: string): string | null } }).localStorage?.getItem(DOCKED_HEIGHT_KEY);
      return raw === null || raw === undefined ? undefined : clampDockedHeight(raw);
    } catch {
      return undefined;
    }
  }
  function fallbackKeepDockedHeight(): void {
    if (deps.keepDockedHeight) {
      deps.keepDockedHeight(dockedHeight);
      return;
    }
    try {
      (globalThis as { localStorage?: { setItem(k: string, v: string): void } }).localStorage?.setItem(DOCKED_HEIGHT_KEY, String(dockedHeight));
    } catch {
      // Storage refused: the height holds until a reload.
    }
  }

  /** Put `pct` on the pane as `--discuss-docked-height`; kept only when `keep`. */
  function applyDockedHeight(pct: unknown, keep: boolean): number {
    dockedHeight = clampDockedHeight(pct);
    const value = `${dockedHeight}dvh`;
    const style = (panel() as HTMLElement).style as { setProperty?: (n: string, v: string) => void } | undefined;
    if (style && typeof style.setProperty === "function") style.setProperty("--discuss-docked-height", value);
    // `#1813`: the channel pane's foot (22-discuss.css) reads the height at the root.
    document.documentElement?.style.setProperty("--discuss-docked-height", value);
    const screen = maybe("screen-main");
    const screenStyle = screen ? (screen as HTMLElement).style as { setProperty?: (n: string, v: string) => void } | undefined : undefined;
    if (screenStyle && typeof screenStyle.setProperty === "function") screenStyle.setProperty("--discuss-docked-height", value);
    const head = maybe("discuss-head");
    if (head) {
      head.setAttribute("aria-valuenow", String(dockedHeight));
      head.setAttribute("aria-valuetext", `Discuss pane ${dockedHeight} percent of the screen high`);
    }
    if (keep) {
      try {
        fallbackKeepDockedHeight();
      } catch {
        // Storage refused: the height holds until a reload.
      }
    }
    return dockedHeight;
  }

  /** Put `px` on the panel as `--discuss-width`; kept on the device only when `keep`. */
  function applyWidth(px: unknown, keep: boolean): number {
    width = clampWidth(px);
    const style = (panel() as HTMLElement).style as { setProperty?: (name: string, value: string) => void } | undefined;
    if (style && typeof style.setProperty === "function") style.setProperty("--discuss-width", `${width}px`);
    // `#1813`: the channel pane's end (22-discuss.css) reads the width at the root, where
    // the overlays anchored to #frame-body can inherit it.
    document.documentElement?.style.setProperty("--discuss-width", `${width}px`);
    // The docked column is sized by the main screen's grid, which reads the same choice there.
    const screen = maybe("screen-main");
    const screenStyle = screen ? (screen as HTMLElement).style as { setProperty?: (name: string, value: string) => void } | undefined : undefined;
    if (screenStyle && typeof screenStyle.setProperty === "function") screenStyle.setProperty("--discuss-width", `${width}px`);
    const handle = maybe("discuss-resize");
    if (handle) {
      handle.setAttribute("aria-valuenow", String(width));
      handle.setAttribute("aria-valuetext", `Discuss panel ${width} pixels wide`);
    }
    if (keep) {
      try {
        deps.keepWidth?.(width);
      } catch {
        // Storage refused: the width holds until a reload, as a refused split does.
      }
    }
    return width;
  }

  /**
   * `#1383 discuss-header-icons`. The header's two layout toggles, stated from the
   * layout in force: dock is pressed while docked, fullscreen while maximized on
   * a desk or full-height on a phone. Their words name the act a press performs.
   */
  function drawHeaderToggles(): void {
    const dock = maybe("discuss-dock-toggle");
    if (dock) {
      const docked = layoutMode === "docked";
      dock.setAttribute("aria-pressed", docked ? "true" : "false");
      dock.setAttribute("aria-label", docked ? "Float panel" : "Dock panel");
      dock.setAttribute("title", docked ? "Float panel" : "Dock panel");
    }
    const full = maybe("discuss-full-toggle");
    if (full) {
      const deskFull = layoutMode === "maximized";
      full.setAttribute("aria-pressed", deskFull || sheetFull ? "true" : "false");
      full.setAttribute("aria-label", deskFull || sheetFull ? "Exit full screen" : "Full screen");
      full.setAttribute("title", deskFull || sheetFull ? "Exit full screen" : "Full screen");
    }
  }

  /** Whether this device draws the desk layouts (the stylesheet's 900px break). */
  function deskLayout(): boolean {
    try {
      const width = document.documentElement?.clientWidth ?? 0;
      return width === 0 || width >= 900;
    } catch {
      return true;
    }
  }

  /** The mode fullscreen restores to, remembered when fullscreen is entered. */
  let beforeFull: DiscussLayoutMode = "overlay";

  /** Stand the phone sheet at full or half height; kept on the device only when `keep`. */
  function applySheet(full: boolean, keep: boolean): boolean {
    sheetFull = full;
    panel().setAttribute("data-sheet", full ? "full" : "half");
    syncSheetRoot();
    drawHeaderToggles();
    // `#2263`: the timeline's default fold differs on a phone's half sheet.
    split.restate();
    if (keep) {
      try {
        deps.keepSheetFull?.(full);
      } catch {
        // Storage refused: the height holds until a reload.
      }
    }
    return sheetFull;
  }

  /**
   * `#1354 discuss-layout-modes`. Stand the panel in `mode`; kept on the device only when
   * `keep`. Docked is drawn by the main screen's grid — the desktop two-column machinery
   * (`#229`): the panel takes the side column's place beside the list, so this only names
   * the mode on both elements and the stylesheet lays it out; no scroll position is ever
   * written here, the scroll owner's stability hold keeping the reader's place across
   * the reflow (#1251). On a phone the stylesheet gives docked no column, so the sheet
   * stands as it did.
   */
  /** Name the layout on `#screen-main` only while the panel stands open in it: a
   * closed panel reserves no column, whatever mode is remembered for reopening. */
  function syncScreenMode(): void {
    const screen = maybe("screen-main");
    if (!screen) return;
    if (!isOpen() || layoutMode === "overlay") screen.removeAttribute("data-discuss");
    else screen.setAttribute("data-discuss", layoutMode);
    // `#2283 vibe-talk-root-has-rules`. The same fact on the root, for the rules that set
    // the channel pane's end there: keyed off the attribute, not a document-wide search.
    const root = document.documentElement;
    if (root) {
      if (!isOpen() || layoutMode === "overlay") root.removeAttribute("data-discuss");
      else if (root.getAttribute("data-discuss") !== layoutMode) root.setAttribute("data-discuss", layoutMode);
    }
  }

  /**
   * `#2283 vibe-talk-root-has-rules`. The half sheet standing open, on the root beside the
   * panel's own `data-sheet` and `hidden`: the pane's foot reads it there (22-discuss.css).
   */
  function syncSheetRoot(): void {
    const root = document.documentElement;
    if (!root) return;
    const half = isOpen() && !sheetFull;
    if (half && !root.hasAttribute("data-discuss-half")) root.setAttribute("data-discuss-half", "");
    if (!half && root.hasAttribute("data-discuss-half")) root.removeAttribute("data-discuss-half");
  }

  function applyMode(mode: DiscussLayoutMode, keep: boolean): DiscussLayoutMode {
    layoutMode = mode;
    panel().setAttribute("data-mode", mode);
    syncScreenMode();
    drawHeaderToggles();
    if (keep) {
      try {
        deps.keepMode?.(mode);
      } catch {
        // Storage refused: the mode holds until a reload.
      }
    }
    return layoutMode;
  }

  /**
   * `#1586`. The one exit from full screen for a message link, shared by
   * every staying jump: the sheet half stands in the #1526 docked row at
   * the height already on the pane (`--discuss-docked-height`, #1552),
   * and a maximized panel exits as its full-screen button exits
   * (`beforeFull`). Runs synchronously on the tap, before the jump, so
   * the landing's scroll-into-view is measured at the partial height.
   */
  function dropToPartialForLink(): void {
    if (!isOpen()) return;
    if (sheetFull) applySheet(false, true);
    if (layoutMode === "maximized") applyMode(beforeFull, true);
  }

  /** Restate the kept layout on the panel: the stored choices, else the defaults. */
  function applyStoredLayout(): void {
    let storedWidth: number | undefined;
    try {
      storedWidth = deps.storedWidth?.();
    } catch {
      storedWidth = undefined;
    }
    applyWidth(storedWidth === undefined ? defaultWidth() : storedWidth, false);
    let storedDocked: number | undefined;
    try {
      storedDocked = deps.storedDockedHeight?.() ?? fallbackStoredDockedHeight();
    } catch {
      storedDocked = undefined;
    }
    applyDockedHeight(storedDocked === undefined ? defaultDockedHeight() : storedDocked, false);
    let storedFull = false;
    try {
      storedFull = deps.storedSheetFull?.() ?? false;
    } catch {
      storedFull = false;
    }
    applySheet(storedFull, false);
    let storedMode: DiscussLayoutMode = "overlay";
    try {
      storedMode = deps.storedMode?.() ?? "overlay";
    } catch {
      storedMode = "overlay";
    }
    applyMode(storedMode === "docked" || storedMode === "maximized" ? storedMode : "overlay", false);
    // `#2263`: the timeline pane's kept height and fold, with the rest of the layout.
    split.applyStored();
  }

  function isOpen(): boolean {
    try {
      return !panel().hidden;
    } catch {
      return false;
    }
  }

  /**
   * `#2301 vibe-talk-ui-review-findings-11-26` item 7 (R13 with R3). The focus in this panel's
   * composer, on #screen-main beside the screen's other frame flags (the `#2283` C3 style:
   * this panel its one writer, no `:has()`), so only the focused composer's Send wears the
   * filled dress and the channel's the quiet one (22-discuss.css).
   */
  function markComposing(on: boolean): void {
    const screen = maybe("screen-main");
    if (!screen) return;
    if (on && !screen.hasAttribute("data-discuss-composing")) screen.setAttribute("data-discuss-composing", "");
    if (!on && screen.hasAttribute("data-discuss-composing")) screen.removeAttribute("data-discuss-composing");
  }

  function setOpen(open: boolean): void {
    panel().hidden = !open;
    // Every exit (close(), the X, Escape, the bar toggle) lands here, so the
    // screen's docked/maximized mark follows openness from this one place.
    syncScreenMode();
    // `#2301` item 7: a closed panel's composer holds no focus, whatever event the hide sent.
    if (!open) markComposing(false);
    // `#2283 vibe-talk-root-has-rules`. Openness itself on the root, from this same one
    // place, for what floats over the panel (the reading strip); the half-sheet fact follows.
    const root = document.documentElement;
    if (root) {
      if (open && !root.hasAttribute("data-discuss-open")) root.setAttribute("data-discuss-open", "");
      if (!open && root.hasAttribute("data-discuss-open")) root.removeAttribute("data-discuss-open");
    }
    syncSheetRoot();
    try {
      deps.byId("discuss-open").setAttribute("aria-expanded", open ? "true" : "false");
    } catch {
      // A host without the bar button still opens and closes.
    }
    // `#1821`: every open and close is kept on the device from this one place.
    try {
      deps.onOpenChange?.(open);
    } catch {
      // Storage refused: openness holds until a reload, as the layout does.
    }
  }

  /**
   * `#1388` landing 1, `#2265`. Restate the strike from the page's read set
   * now: a bullet or section whose cited messages are all done (read, or
   * deleted upstream) is struck (still readable, tappable, foldable); an
   * uncited bullet never is. Class words only — read-aloud still reads
   * struck bullets. Through the strike index, so the current summary and
   * every earlier one move together: with `ids`, one lookup per id; without,
   * only what cites an id whose state moved.
   */
  function strikeFacts(): StrikeFacts {
    return {
      read: (id) => {
        try {
          return deps.isReadNow?.(id) === true;
        } catch {
          return false;
        }
      },
      deleted: (id) => {
        try {
          return deps.isDeletedNow?.(id) === true;
        } catch {
          return false;
        }
      },
      own: (id) => {
        try {
          return deps.isOwnNow?.(id) === true;
        } catch {
          return false;
        }
      },
    };
  }

  function restrike(ids?: readonly string[]): void {
    try {
      if (Array.isArray(ids)) strikeIndex.strikeIds(ids, strikeFacts());
      else strikeIndex.strikeChanged(strikeFacts());
    } catch {
      // Nothing drawn to strike in this host.
    }
  }

  /** `#2265`: index one freshly drawn group and style it from the facts now. */
  function indexStrikes(group: "answer" | "timeline", root: HTMLElement | null, fresh: readonly string[] = []): void {
    try {
      strikeIndex.replace(group, root as never, {
        fresh: new Set(fresh),
        // The timeline strikes earlier summaries only, never a follow-up turn.
        // A daily summary covers its day read or not (#3233), so read state
        // doesn't strike its prose or citations either.
        within: group === "timeline"
          ? (el) => hasWord(el, "discuss-old-body") && !hasWord(el, "discuss-daily")
          : undefined,
      });
      strikeIndex.strikeGroup(group, strikeFacts());
    } catch {
      // No box in this host: nothing to strike.
    }
  }

  /** `#1912`: open or close every fold under `root`, nested folds included. */
  function setDetailsDeep(root: HTMLElement, open: boolean): void {
    for (const kid of Array.from(root.children as unknown as ArrayLike<HTMLElement>)) {
      const el = kid as HTMLElement & { open?: boolean };
      if (el.tagName === "DETAILS") el.open = open;
      setDetailsDeep(el, open);
    }
  }

  /** `#1960`: every DETAILS under `root`, nested folds included. */
  function detailsDeep(root: HTMLElement): HTMLElement[] {
    const found: HTMLElement[] = [];
    const walk = (el: HTMLElement): void => {
      for (const kid of Array.from(el.children as unknown as ArrayLike<HTMLElement>)) {
        const child = kid as HTMLElement;
        if (child.tagName === "DETAILS") found.push(child);
        walk(child);
      }
    };
    walk(root);
    return found;
  }

  /** `#1960`: true only when at least one visible fold stands and every visible fold is open. */
  function allFoldsOpen(root: HTMLElement): boolean {
    const all = detailsDeep(root).filter((el) => !(el as HTMLElement & { hidden?: boolean }).hidden);
    return all.length > 0 && all.every((el) => (el as HTMLElement & { open?: boolean }).open === true);
  }

  interface DiscussToggle {
    button: HTMLButtonElement;
    refresh: () => void;
  }

  /**
   * `#1960 vibe-talk-discuss-header-toggle-colours`: the ONE shared toggle
   * for every expand/collapse-all control in the pane. It says "Expand"
   * when everything is collapsed or anywhere in between (bias to expand
   * all) and "Collapse" only when everything is expanded; tapping applies
   * to all folds under its root. No "all" in the label.
   */
  function makeDiscussToggle(kind: string, root: () => HTMLElement, onAll: (open: boolean) => void, extraOpen?: () => boolean): DiscussToggle {
    const button = document.createElement("button") as HTMLButtonElement;
    button.type = "button";
    button.className = `chip discuss-toggle discuss-toggle--${kind}`;
    const isAllOpen = (): boolean => allFoldsOpen(root()) && (extraOpen === undefined || extraOpen());
    const refresh = (): void => {
      const allOpen = isAllOpen();
      button.textContent = allOpen ? "Collapse" : "Expand";
      button.setAttribute("data-state", allOpen ? "all-open" : "not-all-open");
    };
    button.addEventListener("click", () => {
      onAll(!isAllOpen());
      refresh();
    });
    refresh();
    return { button, refresh };
  }

  /**
   * `#1912`, `#3232`: one line for what the summary is about. The page used
   * to print the unread count as "Covers N messages" while a chunked thread
   * summary also carried a server-written "Covers all M messages" and the
   * model repeated it, so two real numbers stood unlabelled. The window
   * already says which is which.
   */
  function drawCurrentCovers(answer: CatchupAnswer): void {
    const line = maybe("discuss-current-covers");
    if (line === null) return;
    const unread = answer.unread_ids.length > 0
      ? answer.unread_ids.length
      : (answer.window?.unread_count ?? 0);
    const read = answer.window?.read_count ?? 0;
    const noise = answer.window?.noise_hidden ?? 0;
    // `#3469` review: neither summary ingests infrastructure, whatever the
    // toggle says, so both say how much stood inside their bounds. A day
    // whose only traffic was one definition exchange is the case that needs
    // it most, and its count is nothing — the line stands for that alone.
    const system = systemLeftOut(answer.window);
    if (answer.daily === true) {
      const count = answer.window?.count ?? 0;
      const parts = [`Daily summary · ${count} messages over 24 hours`];
      if (system) parts.push(system);
      if (answer.window?.truncated === true) parts.push("older messages outside the bound");
      line.textContent = parts.join(" · ");
      line.hidden = count === 0 && !system;
      return;
    }
    const parts: string[] = [];
    if (unread > 0) parts.push(`${unread} unread summarised`);
    else if ((answer.window?.count ?? 0) > 0) parts.push(`Summarising ${answer.window?.count} messages, none unread`);
    if (read > 0 && unread > 0) parts.push(`${read} read as context`);
    if (noise > 0) parts.push(`${noise} noise hidden`);
    if (system) parts.push(system);
    line.textContent = parts.join(" · ");
    line.hidden = parts.length === 0;
  }

  /**
   * Draw one answer (`discuss-markdown-render`): the server's sanitized render as
   * markup when it sent one, the shaped text as text otherwise. Model text reaches
   * innerHTML only through `text_html` — never directly.
   */
  /**
   * `#1911 vibe-talk-discuss-message-link-opens-new-window`: an in-app citation
   * anchor never opens a new window. The server's renderer stamps every anchor
   * with `target="_blank"`; a citation whose address is one of this app's own
   * (`?c=…&m=…`, the shape `answerTap` routes) has that stamp taken off as it is
   * drawn, so even a tap the routing somehow misses follows the address in this
   * window — where the page applies it as a deep link — instead of opening a
   * second vibe-talk window. External addresses keep their stamp.
   */
  function keepCitationsInApp(root: HTMLElement): void {
    const walk = (node: HTMLElement): void => {
      for (const kid of Array.from(node.children)) {
        const el = kid as HTMLElement;
        if (typeof el.tagName === "string" && el.tagName.toLowerCase() === "a") {
          const href = el.getAttribute("href") ?? "";
          const queryAt = href.indexOf("?");
          if (!href.startsWith("http") && queryAt >= 0
              && deepLinkRefFrom(new URLSearchParams(href.slice(queryAt + 1)).get("m") ?? "") !== null) {
            el.removeAttribute("target");
          }
        }
        walk(el);
      }
    };
    walk(root);
  }

  function drawAnswer(answer: CatchupAnswer, record: string | null): void {
    // `#1497`: a different record than the one standing starts from its own
    // kept folds (none for a fresh summary); the same record redrawn keeps
    // the folds as they stand.
    if (record !== foldRecord) {
      foldRecord = record;
      foldOpen = record === null ? new Set() : keptFoldsFor(record);
    }
    if (record !== null) lastFoldRecord = record;
    // `#2263`: the summary pane is its own scroller; a redraw never moves it (the
    // replace below could clamp its scroll for a moment), it stays where the reader left it.
    const summaryPane = maybe("discuss-current-section") as (HTMLElement & { scrollTop?: number }) | null;
    const summaryScroll = summaryPane?.scrollTop ?? 0;
    const box = deps.byId("discuss-answer");
    box.replaceChildren();
    drawCurrentCovers(answer);
    if (answer.text_html !== "") {
      setClassWord(box, "discuss-answer--plain", false);
      insertSanitizedHtml(box, answer.text_html);
      // `#3232`: a saved chunked summary still carries the old coverage
      // sentence as its first paragraph; the covers line above says it
      // properly now. Taken off the drawn tree, so the one html sink still
      // only ever receives the server's render whole.
      const first = box.children[0] as HTMLElement | undefined;
      if (first !== undefined && first.tagName === "P"
          && /^Covers all \d+ messages of this thread\.$/.test(first.textContent ?? "")) {
        first.remove();
      }
      keepCitationsInApp(box);
      // `#1387 discuss-collapsible-sections`: workstream sections fold, all
      // collapsed, with one Expand/Collapse-all bar at the top of the answer.
      const folds = foldSectionsByHeading(box as never, (tag) => document.createElement(tag) as never, foldOpen);
      if (folds > 0) {
        // `#1960`: Terms stands under the same Current summary header, so
        // it counts: "Collapse" only when the answer's folds AND Terms
        // are all open, and the toggle opens/closes Terms with them. A
        // host without the section or Terms falls back to the answer.
        const toggle = makeDiscussToggle("current", () => box as unknown as HTMLElement, (open) => {
          setAllSections(box as never, open);
          const terms = maybe("discuss-terms") as (HTMLElement & { open?: boolean }) | null;
          if (terms !== null && !terms.hidden) terms.open = open;
          keepFoldsNow(box);
        }, () => {
          const terms = maybe("discuss-terms") as (HTMLElement & { hidden?: boolean; open?: boolean }) | null;
          return terms === null || terms.hidden === true || terms.open === true;
        });
        currentToggleRefresh = toggle.refresh;
        for (const kid of Array.from(box.children)) {
          if ((kid as HTMLElement).tagName === "DETAILS") {
            kid.addEventListener("toggle", () => {
              keepFoldsNow(box);
              toggle.refresh();
            });
          }
        }
        toggle.refresh();
        // `#1960`: the toggle stands to the RIGHT of the densely packed
        // header lines (title + Covers) in the section head; a host
        // without that head keeps it at the top of the answer.
        const head = maybe("discuss-current-head");
        if (head !== null) {
          for (const kid of Array.from(head.children as unknown as ArrayLike<HTMLElement>)) {
            if (String((kid as HTMLElement).className ?? "").includes("discuss-toggle")) {
              head.removeChild(kid as never);
            }
          }
          head.appendChild(toggle.button as never);
        } else {
          const bar = document.createElement("div");
          bar.className = "discuss-toggle-bar discuss-toggle-bar--current";
          bar.appendChild(toggle.button);
          box.prepend(bar);
        }
      }
    } else {
      setClassWord(box, "discuss-answer--plain", true);
      box.textContent = answer.text.replace(/^Covers all \d+ messages of this thread\.\n?\n?/, "");
    }
    if (summaryPane !== null && typeof summaryPane.scrollTop === "number" && summaryPane.scrollTop !== summaryScroll) {
      summaryPane.scrollTop = summaryScroll;
    }
    // `#1388` landing 1: the strike stands from this draw (a plain draw has
    // no citation links to map, so nothing is struck there). `#2265`: the
    // answer's bullets join the strike index, replacing the last draw's.
    indexStrikes("answer", answer.daily === true ? null : box, answer.fresh_ids);
    drawSearchHits();
  }

  /**
   * `#1787`. While a replacement is read, the standing terms are the previous
   * summary's: dim them (the stylesheet's `data-stale` rule) and say so in
   * their heading, so they never present as the new answer's. The next
   * `drawTerms` — the new answer's, or the restored one's — clears the mark.
   */
  function markTermsStale(): void {
    const box = maybe("discuss-terms");
    if (box === null || box.hidden) return;
    box.setAttribute("data-stale", "true");
    const summary = maybe("discuss-terms-summary");
    if (summary !== null && !summary.textContent.includes("previous summary")) {
      summary.textContent = `${summary.textContent} · from the previous summary`;
    }
  }

  /** The terms the answer did not understand, collapsed (`#1351`). */
  function drawTerms(answer: CatchupAnswer): void {
    const box = deps.byId("discuss-terms");
    box.removeAttribute("data-stale");
    box.hidden = answer.unknown_terms.length === 0;
    // `#1960`: Terms counts toward the Current toggle, so its standing
    // (shown or hidden) restates the toggle's label.
    if (currentToggleRefresh !== null) currentToggleRefresh();
    if (answer.unknown_terms.length === 0) return;
    deps.byId("discuss-terms-summary").textContent =
      `Terms I didn't understand (${answer.unknown_terms.length})`;
    const list = deps.byId("discuss-terms-list");
    list.replaceChildren();
    for (const term of answer.unknown_terms) {
      const item = document.createElement("li");
      item.textContent = term;
      list.appendChild(item);
    }
  }

  /**
   * A tap inside the answer or the timeline (`#1395 discuss-scope-binding`;
   * `#1911` for the timeline): the single
   * tap-routing function. An in-app citation link is routed — through the
   * view's binding decision when wired, as a plain jump otherwise — and
   * anything else goes on. The server marks a cache-resolved citation
   * outside the window with `scope=out` in its address; that flag, and
   * only that, makes the tap out-of-scope.
   */
  function answerTap(event: Event, container: HTMLElement): void {
    let node: unknown = event.target;
    while (node !== null && node !== undefined) {
      const el = node as HTMLElement;
      if (typeof el.tagName === "string" && el.tagName.toLowerCase() === "a") {
        const href = el.getAttribute("href") ?? "";
        const queryAt = href.indexOf("?");
        if (!href.startsWith("http") && queryAt >= 0) {
          const params = new URLSearchParams(href.slice(queryAt + 1));
          const ref = deepLinkRefFrom(params.get("m") ?? "");
          if (ref !== null) {
            event.preventDefault();
            const linkRef: MessageLinkRef = {
              service: ref.provider,
              channel: ref.channel,
              message: ref.message,
              thread: ref.thread,
            };
            if (deps.onLinkTap) deps.onLinkTap(linkRef, params.get("scope") === "out");
            else {
              dropToPartialForLink();
              deps.onJump(linkRef);
            }
          }
        }
        return;
      }
      if (el === (container as unknown)) break;
      node = (el as { parentNode?: unknown }).parentNode;
    }
    // The timeline (earlier summaries, follow-up turns) has no read-aloud
    // blocks: a tap no citation took is simply not the panel's (`#1911`).
    if (container !== (deps.byId("discuss-answer") as unknown as HTMLElement)) return;
    // `#1501 discuss-read-aloud-parity`. No citation took the tap: a tap on
    // a drawn block reads from that block only while this summary's read is
    // already active (`#1543`); an inactive tap selects or does nothing. A
    // fold's summary (its tap folds) and the collapse bar keep their own acts.
    if (!summaryReadActive || !deps.readDocument || lastScope === null || lastAnswer === null) return;
    let box: HTMLElement;
    try {
      box = deps.byId("discuss-answer");
    } catch {
      return;
    }
    let nodeUp: unknown = event.target;
    while (nodeUp !== null && nodeUp !== undefined && nodeUp !== (box as unknown)) {
      const elUp = nodeUp as HTMLElement;
      const tagUp = typeof elUp.tagName === "string" ? elUp.tagName.toLowerCase() : "";
      if (tagUp === "summary" || elUp.className === "discuss-collapse-bar" || String(elUp.className ?? "").includes("discuss-toggle")) return;
      nodeUp = (elUp as { parentNode?: unknown }).parentNode;
    }
    const blocks = discussBlocks(box);
    let tapped: unknown = event.target;
    while (tapped !== null && tapped !== undefined && tapped !== (box as unknown)) {
      const at = blocks.indexOf(tapped as HTMLElement);
      if (at >= 0) {
        readAloud(at);
        return;
      }
      tapped = (tapped as { parentNode?: unknown }).parentNode;
    }
  }

  /** The staleness banner over a saved summary (`discuss-summary-staleness-update`). */
  function drawStale(shape: CatchupRecordShape): void {
    const stale = shape.staleness;
    const box = deps.byId("discuss-stale");
    const staleNow = stale !== null && (stale.new_unread > 0 || stale.marked_read > 0);
    box.hidden = !staleNow || shape.summary === null;
    if (!staleNow || stale === null) return;
    deps.byId("discuss-stale-text").textContent =
      `${stale.new_unread} new unread · ${stale.marked_read} marked read since summary`;
    // `#2073`: New summary is disabled with its reason when nothing is
    // new; Update stays offered (it still clears the green).
    const fresh = maybe("discuss-new-summary") as HTMLButtonElement | null;
    if (fresh !== null) {
      const none = stale.new_unread === 0;
      fresh.disabled = pending || none;
      fresh.title = none ? "No new messages since the last summary" : "Summarize only the new messages as a fresh summary";
      if (none) fresh.setAttribute("aria-disabled", "true");
      else fresh.removeAttribute("aria-disabled");
    }
    const update = maybe("discuss-update") as HTMLButtonElement | null;
    if (update !== null) {
      const daily = shape.summary?.daily === true;
      update.disabled = pending || daily;
      update.title = daily
        ? "A daily summary covers its stated day; use New summary for what arrived since"
        : "Summarize only what is new and merge it in";
    }
  }

  /**
   * The timeline under the current summary (`#1912`): follow-up Q/A pairs and
   * superseded summaries, interleaved in the order the record returns (its
   * timestamp order). A pair collapses together under "Follow-up question
   * <datetime>", so a long answer never reads as a summary; an earlier summary
   * shares the current summary's folded style and opens headings-first, with a
   * small expand-all to the right of its header for the second step.
   */
  /**
   * One follow-up question and its answer as a collapsible pair (`#2137`). `#2263`: the
   * newest pair stands open in the Latest block, the rest folded in the timeline.
   */
  function drawPair(pair: DiscussEntryShape[], latest: boolean): HTMLElement {
    const opening = pair[0];
    const when = opening !== undefined && opening.kind === "turn" ? opening.at_ms : 0;
    const details = document.createElement("details");
    details.className = latest ? "discuss-qa discuss-collapsible discuss-latest-qa" : "discuss-qa discuss-collapsible";
    if (opening !== undefined) details.setAttribute("data-entry-key", timelineEntryKey(opening));
    const summary = document.createElement("summary");
    summary.className = "discuss-collapsible-head";
    const label = document.createElement("span");
    label.className = "discuss-collapsible-label";
    // `#2137`: the folded header carries the verbatim question, so the
    // pair can be told apart from a summary without opening it. `#2263`: the
    // Latest pair's header is one sticky line that keeps the question in view
    // while the block stands on the answer's first line.
    const name = latest ? "Latest" : "Follow-up question";
    const asked = opening !== undefined && opening.kind === "turn" && opening.speaker === "you" ? opening.text : "";
    label.textContent = asked !== ""
      ? `${name} ${when > 0 ? summaryTimeLabel(when, nowMs()) : "—"} — ${asked}`
      : `${name} ${when > 0 ? summaryTimeLabel(when, nowMs()) : "—"}`;
    if (latest) label.setAttribute("title", label.textContent);
    summary.appendChild(label);
    details.appendChild(summary);
    const body = document.createElement("div");
    body.className = "discuss-qa-body";
    for (const entry of pair) {
      if (entry.kind !== "turn") continue;
      const line = document.createElement("p");
      line.className = entry.speaker === "you" ? "discuss-turn discuss-you" : "discuss-turn discuss-agent";
      // `#2137`: label each paragraph so model text can never sit in
      // the question's place.
      const turnLabel = document.createElement("span");
      turnLabel.className = "discuss-turn-label";
      turnLabel.textContent = entry.speaker === "you" ? "You" : "Discuss";
      line.appendChild(turnLabel);
      if (entry.text_html !== "") insertSanitizedHtml(line, entry.text_html);
      else line.appendChild(document.createTextNode(entry.text));
      body.appendChild(line);
    }
    details.appendChild(body);
    if (latest) (details as HTMLDetailsElement).open = true;
    return details as HTMLElement;
  }

  /**
   * `#2263`. The newest follow-up pair, open in its own Latest block between the timeline and
   * the composer; hidden when the record ends on a summary. A host without the block keeps
   * the pair in the timeline as before.
   */
  function drawLatest(latest: DiscussEntryShape[]): void {
    const box = maybe("discuss-latest");
    if (box === null) return;
    box.replaceChildren();
    const first = latest[0];
    if (first === undefined) {
      box.hidden = true;
      split.showLatest(null);
      return;
    }
    box.appendChild(drawPair(latest, true) as never);
    box.hidden = false;
    keepCitationsInApp(box);
    split.showLatest(timelineEntryKey(first));
  }

  function drawTimeline(entries: DiscussEntryShape[], scope: DiscussScope): void {
    searchTimeline = entries;
    const box = deps.byId("discuss-timeline");
    // `#2263`: the newest follow-up pair stands in the Latest block (where the host has
    // one); the timeline pane keeps the reader's row through this redraw.
    const hasLatest = maybe("discuss-latest") !== null;
    const { history, latest } = hasLatest ? splitLatestPair(entries) : { history: entries, latest: [] as DiscussEntryShape[] };
    const scopeKey = scopeKeyOf(scope);
    const restoreRow = split.holdTimelineRow(scopeKey);
    box.replaceChildren();
    // `#2134 vibe-talk-discuss-timeline-expand-inline`: the toggle stands
    // on the Timeline header row, straight right of the label, with no row
    // of its own; a host without that head keeps it atop the timeline.
    const head = maybe("discuss-timeline-head");
    if (head !== null) {
      for (const kid of Array.from(head.children as unknown as ArrayLike<HTMLElement>)) {
        if (String((kid as HTMLElement).className ?? "").includes("discuss-toggle")) {
          head.removeChild(kid as never);
        }
      }
    }
    drawLatest(latest);
    if (history.length === 0) {
      indexStrikes("timeline", null);
      split.drawHead(scopeKey, 0, 0);
      restoreRow();
      return;
    }
    const timelineToggle = makeDiscussToggle("timeline", () => box as unknown as HTMLElement, (open) => setDetailsDeep(box as unknown as HTMLElement, open));
    if (head !== null) {
      head.appendChild(timelineToggle.button as never);
    } else {
      const bar = document.createElement("div");
      bar.className = "discuss-toggle-bar discuss-toggle-bar--timeline";
      bar.appendChild(timelineToggle.button);
      box.appendChild(bar);
    }
    let at = 0;
    let rows = 0;
    let summaries = 0;
    while (at < history.length) {
      const entry = history[at];
      if (entry === undefined) break;
      if (entry.kind === "turn") {
        const pair: DiscussEntryShape[] = [entry];
        at += 1;
        if (entry.speaker === "you" && at < history.length) {
          const next = history[at];
          if (next !== undefined && next.kind === "turn" && next.speaker !== "you") {
            pair.push(next);
            at += 1;
          }
        }
        rows += 1;
        box.appendChild(drawPair(pair, false));
      } else {
        at += 1;
        rows += 1;
        summaries += 1;
        const details = document.createElement("details");
        details.className = "discuss-old discuss-collapsible";
        details.setAttribute("data-entry-key", timelineEntryKey(entry));
        const summary = document.createElement("summary");
        summary.className = "discuss-collapsible-head discuss-old-head";
        const label = document.createElement("span");
        label.className = "discuss-collapsible-label";
        const count = entry.answer.window?.unread_count ?? entry.answer.unread_ids.length;
        // `#2073`: the range this earlier summary covers, from its own
        // covered links (oldest first): first to last covered time.
        const links = entry.answer.footer_links;
        const first = links.at(0)?.label.split(" · ")[0] ?? "";
        const last = links.at(-1)?.label.split(" · ")[0] ?? "";
        const range = first !== "" && last !== "" ? (first === last ? ` · covers ${first}` : ` · covers ${first}–${last}`) : "";
        // An earlier summary says what it left out too (`#3469` review): its
        // record carries the same window, and a reader comparing two days
        // shouldn't have to reopen one to learn why it looks quieter.
        const leftOut = systemLeftOut(entry.answer.window);
        label.textContent = (entry.answer.daily === true
          ? `Daily summary · ${entry.created_ms > 0 ? summaryTimeLabel(entry.created_ms, nowMs()) : "—"} · ${entry.answer.window?.count ?? 0} messages over 24 hours`
          : `Earlier summary · ${entry.created_ms > 0 ? summaryTimeLabel(entry.created_ms, nowMs()) : "—"} · ${count} unread${range}`)
          + (leftOut ? ` · ${leftOut}` : "");
        summary.appendChild(label);
        const body = document.createElement("div");
        body.className = entry.answer.daily === true ? "discuss-old-body discuss-daily" : "discuss-old-body";
        if (entry.answer.text_html !== "") {
          insertSanitizedHtml(body, entry.answer.text_html);
          foldSectionsByHeading(body as never, (tag) => document.createElement(tag) as never);
        } else {
          body.textContent = entry.answer.text;
        }
        // `#2133`: an earlier summary shows its own processed list where
        // its stored record keeps the links, as a collapsible suffix.
        {
          const citedOld = new Set(entry.answer.cited_ids);
          if (entry.answer.footer_links.some((link) => !citedOld.has(link.id))) {
            const proc = document.createElement("details");
            proc.className = "discuss-old-processed";
            const head = document.createElement("summary");
            head.textContent = "Other messages processed:";
            proc.appendChild(head);
            proc.appendChild(buildProcessedList(entry.answer, scope));
            body.appendChild(proc);
          }
        }
        // `#1960`: the same single toggle as the other headers. It lives
        // in this summary, so its tap never folds this row: opening opens
        // this row and every fold in its body; collapsing closes only
        // the body's folds and keeps this row open to show them closed.
        const oldToggle = makeDiscussToggle("old", () => body as unknown as HTMLElement, (open) => {
          details.open = true;
          setDetailsDeep(body as unknown as HTMLElement, open);
          details.open = true;
        });
        oldToggle.button.className = `${oldToggle.button.className} discuss-old-toggle`;
        oldToggle.button.addEventListener("click", (event) => {
          event.preventDefault();
          event.stopPropagation();
        });
        for (const fold of detailsDeep(body as unknown as HTMLElement)) {
          fold.addEventListener("toggle", () => oldToggle.refresh());
        }
        oldToggle.refresh();
        summary.appendChild(oldToggle.button);
        details.appendChild(summary);
        details.appendChild(body);
        box.appendChild(details);
      }
    }
    for (const fold of detailsDeep(box as unknown as HTMLElement)) {
      fold.addEventListener("toggle", () => timelineToggle.refresh());
    }
    timelineToggle.refresh();
    keepCitationsInApp(box);
    // `#2265`: earlier summaries' bullets join the strike index, so a Done
    // on a message they cite strikes them as it strikes the current one.
    indexStrikes("timeline", box);
    split.drawHead(scopeKey, rows, summaries);
    restoreRow();
    drawSearchHits();
  }

  /** `#2136`. The summaries search filters: the current one, then every earlier one. */
  function searchSources(): { place: string; answer: CatchupAnswer }[] {
    const sources: { place: string; answer: CatchupAnswer }[] = [];
    if (lastAnswer !== null) sources.push({ place: "Current summary", answer: lastAnswer });
    for (const entry of searchTimeline) {
      if (entry.kind !== "summary") continue;
      const when = entry.created_ms > 0 ? summaryTimeLabel(entry.created_ms, nowMs()) : "—";
      sources.push({ place: `Earlier summary · ${when}`, answer: entry.answer });
    }
    return sources;
  }

  /** `#2136`. Draw the flat hit list for the typed query; nothing typed, no list. */
  function drawSearchHits(): void {
    const box = maybe("discuss-search");
    const input = maybe("discuss-search-input") as HTMLInputElement | null;
    const list = maybe("discuss-search-results");
    const status = maybe("discuss-search-status");
    if (box === null || input === null || list === null || box.hidden) return;
    const query = String(input.value ?? "");
    list.replaceChildren();
    if (summarySearchWords(query).length === 0) {
      if (status !== null) status.textContent = searchSources().length === 0 ? "No summary yet to search." : "";
      return;
    }
    const hits = summarySearchHits(searchSources(), query);
    if (status !== null) status.textContent = hits.length === 0 ? "No summary rows match." : `${hits.length} matching row${hits.length === 1 ? "" : "s"}`;
    for (const hit of hits) {
      const item = document.createElement("li");
      item.className = "discuss-search-hit";
      const place = document.createElement("span");
      place.className = "discuss-search-place";
      place.textContent = hit.heading !== "" ? `${hit.place} — ${hit.heading}` : hit.place;
      item.appendChild(place);
      const body = document.createElement("div");
      body.className = "discuss-search-body";
      if (hit.row !== null && hit.row !== undefined) body.appendChild(hit.row as Node);
      else body.textContent = hit.text;
      item.appendChild(body);
      list.appendChild(item);
    }
    keepCitationsInApp(list as HTMLElement);
  }

  /** `#2136`. Open or close the summary search; opening focuses its field. */
  function toggleSearch(): void {
    const box = maybe("discuss-search");
    const toggle = maybe("discuss-search-toggle");
    if (box === null) return;
    box.hidden = !box.hidden;
    if (toggle !== null) toggle.setAttribute("aria-expanded", box.hidden ? "false" : "true");
    if (!box.hidden) {
      // `#3433 clipped-stills`: room first, then the focus the field can only take standing.
      split.stateRoom();
      drawSearchHits();
      const input = maybe("discuss-search-input") as HTMLInputElement | null;
      if (input !== null && typeof input.focus === "function") input.focus();
    }
  }

  /**
   * One incremental Update (`#1388` landing 2): the banner's button. One
   * delta call over only the new messages; the merged summary is drawn with
   * its new parts green (landing 1's restrike). A host without the Update
   * route falls back to a full Summarize, as before landing 2.
   */
  function updateFor(scope: DiscussScope): void {
    if (pending) return;
    if (!deps.catchupUpdate) {
      fetchFor(scope, null);
      return;
    }
    const stands = capture();
    if (!stands()) return;
    generation += 1;
    const asked = generation;
    lastScope = scope;
    deps.byId("discuss-scope").textContent = scope.label;
    setTitle(scope);
    sayStatus("Updating…");
    deps.byId("discuss-retry").hidden = true;
    // `#1787`: the standing summary's terms are the old one's while it updates.
    markTermsStale();
    setPending(true);
    void deps.catchupUpdate(scope.channelId, scope).then(
      (value) => {
        setPending(false, asked);
        if ((asked !== generation || !stands()) || !isOpen()) return;
        const answer = asCatchupAnswer(value);
        lastAnswer = answer;
        scopeAnswers.set(scopeKeyOf(scope), { scope, answer, readCreatedMs });
        sayStatus("Updated.");
        drawAnswer(answer, null);
        drawTerms(answer);
        drawFooter(answer, scope);
        const stampLine = formatStampLine(answer.stamp, answer);
        deps.byId("discuss-stamp").textContent = stampLine;
        deps.byId("discuss-stamp").hidden = stampLine === "";
        recordFor(scope, true, stands);
      },
      (error: unknown) => {
        setPending(false, asked);
        if ((asked !== generation || !stands()) || !isOpen()) return;
        // `#1787`: the old summary stands again, its terms current once more.
        if (lastAnswer !== null) drawTerms(lastAnswer);
        const refusal = discussRefusal(error);
        if (refusal?.standing) {
          sayError(refusal.hint);
          deps.showError?.(refusal.hint);
          return;
        }
        const message = refusal ? refusal.hint : error instanceof Error ? error.message : String(error);
        sayError(message);
        deps.showError?.(message);
      },
    );
  }

  /**
   * One fresh New summary (`#2073`): the banner's second button. One call
   * over only the new messages; the answer stands alone on top and the
   * previous summary joins the timeline as an earlier summary (drawn by
   * the record reload after it). A host without the route falls back to a
   * full Summarize, as Update does without its route.
   */
  function newSummaryFor(scope: DiscussScope): void {
    if (pending) return;
    if (!deps.catchupNewSummary) {
      fetchFor(scope, null);
      return;
    }
    const stands = capture();
    if (!stands()) return;
    generation += 1;
    const asked = generation;
    lastScope = scope;
    deps.byId("discuss-scope").textContent = scope.label;
    setTitle(scope);
    sayStatus("Summarizing the new messages…");
    deps.byId("discuss-retry").hidden = true;
    markTermsStale();
    setPending(true);
    void deps.catchupNewSummary(scope.channelId, scope).then(
      (value) => {
        setPending(false, asked);
        if ((asked !== generation || !stands()) || !isOpen()) return;
        const answer = asCatchupAnswer(value);
        lastAnswer = answer;
        scopeAnswers.set(scopeKeyOf(scope), { scope, answer, readCreatedMs });
        const coveredTimes = previewUnread.filter((ref) => answer.unread_ids.includes(ref.id) && ref.at_ms !== null).map((ref) => ref.at_ms as number);
        if (coveredTimes.length) recordCoverage(scope, Math.min(...coveredTimes), Math.max(...coveredTimes));
        drawUncovered();
        sayStatus("New summary.");
        drawAnswer(answer, null);
        drawTerms(answer);
        drawFooter(answer, scope);
        const stampLine = formatStampLine(answer.stamp, answer);
        deps.byId("discuss-stamp").textContent = stampLine;
        deps.byId("discuss-stamp").hidden = stampLine === "";
        recordFor(scope, true, stands);
      },
      (error: unknown) => {
        setPending(false, asked);
        if ((asked !== generation || !stands()) || !isOpen()) return;
        if (lastAnswer !== null) drawTerms(lastAnswer);
        const refusal = discussRefusal(error);
        if (refusal?.standing) {
          sayError(refusal.hint);
          deps.showError?.(refusal.hint);
          return;
        }
        const message = refusal ? refusal.hint : error instanceof Error ? error.message : String(error);
        sayError(message);
        deps.showError?.(message);
      },
    );
  }

  /** Send the composer's question: one follow-up, appended to the timeline. */
  function sendFollowup(): void {
    if (pending || lastScope === null || lastAnswer === null) return;
    const box = deps.byId("discuss-followup") as HTMLTextAreaElement;
    const text = box.value.trim();
    if (text === "") return;
    const stands = capture();
    if (!stands()) return;
    generation += 1;
    const asked = generation;
    const epoch = credentialEpoch;
    const scope = lastScope;
    setPending(true);
    // `#3319`: acknowledge on the press itself. The model call can take
    // many seconds, and a status line far from the composer read as a
    // button that did nothing; Send says Sending, disabled, at once.
    const send = deps.byId("discuss-send") as HTMLButtonElement;
    send.disabled = true;
    send.textContent = "Sending…";
    box.readOnly = true;
    sayStatus("Sending your question…");
    const latest = maybe("discuss-latest");
    if (latest !== null) {
      const asked = document.createElement("p");
      asked.className = "discuss-qa discuss-sending";
      asked.textContent = text;
      latest.appendChild(asked as never);
      latest.hidden = false;
    }
    void deps.catchupFollowup(scope.channelId, scope, text).then(
      () => {
        // The controls come back where nothing newer owns them, closed
        // panel included: a close cleared the pending owner, so the
        // owner check alone left the box read-only on the next open.
        if (setPending(false, asked) || !pending) { send.disabled = false; send.textContent = "Send"; box.readOnly = false; }
        if ((epoch !== credentialEpoch || !stands())) return;
        // The device copy goes whatever the panel did meanwhile
        // (`#3469` fold review). Closing moves the generation, and the
        // clear used to sit behind that check, so a question that
        // landed after the panel closed came back on the next open
        // looking unsent. Only the credential gets a say here; the
        // drawing below still answers to the generation.
        deps.onFollowupCleared?.(scope, text);
        if ((asked !== generation || !stands()) || !isOpen()) return;
        box.value = "";
        sayStatus("Answered below.");
        recordFor(scope, true, stands);
      },
      (error: unknown) => {
        if (setPending(false, asked) || !pending) { send.disabled = false; send.textContent = "Send"; box.readOnly = false; }
        if ((asked !== generation || !stands()) || !isOpen()) return;
        sayError(error instanceof Error ? error.message : String(error));
        deps.byId("discuss-retry").hidden = true;
      },
    );
  }

  /** Read the saved record and draw it; reopening asks nothing of the model. */
  function recordFor(scope: DiscussScope, quiet = false, heldStands?: () => boolean): void {
    // The caller's capture where the read finishes its act (`#3469`), as
    // `previewFor` takes one: a fresh capture here would validate a
    // replacement a nested call had already forgotten for.
    const stands = heldStands ?? capture();
    if (!stands()) return;
    const asked = generation;
    void deps.catchupRecord(scope.channelId, scope).then(
      (value) => {
        if ((asked !== generation || !stands()) || !isOpen()) return;
        const shape = asCatchupRecord(value);
        if (shape.summary !== null) {
          lastAnswer = shape.summary;
          readCreatedMs = shape.created_ms;
          scopeAnswers.set(scopeKeyOf(scope), { scope, answer: shape.summary, readCreatedMs });
          // `#1842`: a saved record seeds the scope's covered end where this
          // device kept none, so the default still starts at the last summary.
          if (coverageOf(scope).ranges.length === 0 && shape.created_ms > 0) {
            recordCoverage(scope, null, shape.created_ms);
          }
          drawAnswer(shape.summary, recordKeyFor(scope, shape.created_ms));
          drawTerms(shape.summary);
          drawFooter(shape.summary, scope);
          const stampLine = formatStampLine(shape.summary.stamp, shape.summary);
          deps.byId("discuss-stamp").textContent = stampLine;
          deps.byId("discuss-stamp").hidden = stampLine === "";
          if (!quiet) {
            sayStatus(`Saved summary · ${shape.created_ms > 0 ? summaryTimeLabel(shape.created_ms, nowMs()) : "—"}`);
          }
        }
        drawStale(shape);
        drawTimeline(shape.timeline, scope);
      },
      () => {
        // No record to draw (or none readable): the preview's offer stands.
      },
    );
  }

  /** One summary's uncited covered links as a dense jump list (`#1540`). */
  function buildProcessedList(answer: CatchupAnswer, scope: DiscussScope): HTMLUListElement {
    const cited = new Set(answer.cited_ids);
    const list = document.createElement("ul");
    list.className = "discuss-processed-list";
    const visible = answer.footer_links.filter((link) => !cited.has(link.id));
    visible.forEach((link, index) => {
      const item = document.createElement("li");
      const button = document.createElement("button");
      button.type = "button";
      button.className = "discuss-link";
      button.textContent = link.label.split(" · ")[0] ?? link.label;
      drawn.listen(button, "click", () => {
        const ref: MessageLinkRef = {
          service: deps.serviceName(scope.channelId),
          channel: scope.channelId,
          message: link.id,
          thread: link.thread_id,
        };
        // `#2080`: footer times route like citations, through the binding, so
        // they stay in the current view too; a plain-jump host keeps the old way.
        if (deps.onLinkTap) deps.onLinkTap(ref, false);
        else {
          dropToPartialForLink();
          deps.onJump(ref);
        }
      });
      item.appendChild(button);
      if (index < visible.length - 1) item.appendChild(document.createTextNode(", "));
      list.appendChild(item);
    });
    return list;
  }

  /** Draw the summary's processed section and the footer's mark buttons. */
  function drawFooter(answer: CatchupAnswer, scope: DiscussScope): void {
    const covered = answer.unread_ids.length;
    const footer = deps.byId("discuss-footer");
    footer.hidden = covered === 0 || answer.daily === true;
    // `#2133`: the processed list is a collapsible suffix of the summary
    // itself, just before Terms — shown only where the record keeps links.
    // A host without the section keeps the old footer-only drawing.
    const processed = maybe("discuss-processed") as HTMLDetailsElement | null;
    if (processed !== null) {
      const citedNow = new Set(answer.cited_ids);
      const hasProcessed = answer.footer_links.some((link) => !citedNow.has(link.id));
      processed.hidden = !hasProcessed;
      if (hasProcessed) {
        const covers = maybe("discuss-covers");
        if (covers !== null) covers.textContent = "Other messages processed:";
        const list = maybe("discuss-links");
        if (list !== null) list.replaceChildren(...Array.from(buildProcessedList(answer, scope).children));
      }
    }
    if (covered === 0) return;
    const unmarkable = deps.byId("discuss-unmarkable");
    if (answer.unread_ids.length !== answer.markable_ids.length) {
      unmarkable.hidden = false;
      unmarkable.textContent = `${answer.unread_ids.length - answer.markable_ids.length} can't be marked here`;
    } else {
      unmarkable.hidden = true;
      unmarkable.textContent = "";
    }
  }

  let previewUnread: CatchupUnreadRef[] = [];
  let previewWindowCount = 0;
  let boundCount = 0;
  // `#1524`: the bound's explicit start when set by the hours end; null means
  // the count end owns it and the start is that count's oldest message.
  let boundStartMs: number | null = null;
  // `#1817`: which end owns the bound ("count" | "hours" | "since"), the
  // hours exactly as typed when the hours end owns it, and the bound input
  // being edited right now. While an input is being edited its text is the
  // owner's and is never rewritten; only the dependent end follows.
  let boundOwner: "count" | "hours" | "since" | null = null;
  let boundHours: number | null = null;
  // `#2244`: the unit the hours field shows, and the value as typed in it while the hours end
  // owns the bound (`boundHours` is always hours). The unit follows the bound's length while
  // another end owns it, and stays the typed one while the reader's own value stands.
  let boundUnit: BoundUnit = "hours";
  let boundTyped: number | null = null;
  let editingBoundInput: HTMLInputElement | null = null;
  let drawingBound = false;
  let lastSinceMs: number | null = null;
  let pending = false;
  // The generation that asked for the pending state, where one did.
  let pendingFor: number | null = null;

  function nowMs(): number {
    return deps.now ? deps.now() : Date.now();
  }

  /** The bound as drawn: count, start and hours, from the one state. */
  function currentBound(): { count: number; sinceMs: number | null; hours: number } {
    if (boundStartMs !== null) {
      let count = 0;
      for (const ref of previewUnread) if (ref.at_ms === null || ref.at_ms >= boundStartMs) count += 1;
      // `#1817`: an hours window covering no unread is a valid bound (count
      // 0); it is never snapped to the newest unread. Hours as typed win;
      // a start set by the clock end restates floored to one decimal.
      return {
        count,
        sinceMs: boundStartMs,
        hours: boundOwner === "hours" && boundHours !== null ? boundHours : hoursFloor1(boundStartMs, nowMs()),
      };
    }
    const bound = boundForCount(previewUnread, boundCount || previewUnread.length);
    return { count: bound.count, sinceMs: bound.sinceMs, hours: hoursFloor1(bound.sinceMs, nowMs()) };
  }

  /** Say one thing on the panel's status line, as progress. */
  function sayStatus(text: string, detail: string = ""): void {
    const line = deps.byId("discuss-status");
    line.textContent = text;
    line.className = "";
    line.setAttribute("role", "status");
    sayStatusDetail(detail);
  }

  /**
   * `#2301 vibe-talk-ui-review-findings-11-26` item 9 (R5): the status says the short thing, and
   * what it needs explaining stands one tap away behind its (i) (closed each time the status
   * changes); with nothing to explain both are down.
   */
  function sayStatusDetail(detail: string): void {
    const info = maybe("discuss-status-info");
    const more = maybe("discuss-status-detail");
    if (info === null || more === null) return;
    more.textContent = detail;
    more.hidden = true;
    info.hidden = detail === "";
    info.setAttribute("aria-expanded", "false");
    info.setAttribute("aria-label", detail === "" ? "" : `More: ${detail}`);
    info.setAttribute("title", detail);
  }

  /**
   * Say one failure on the status line, as an error: red in both themes and
   * announced (`role="alert"`). `#1844`: a failure used to stand in the same
   * muted ink as "Reading…", so it read as progress.
   */
  function sayError(text: string): void {
    const line = deps.byId("discuss-status");
    line.textContent = text;
    line.className = "discuss-status--error";
    line.setAttribute("role", "alert");
    sayStatusDetail("");
  }

  /**
   * Say whether a request is in flight, here and on the page's entry
   * points. Pending has an owner (`#3469` review): every handler used
   * to clear it before checking its generation, so a request the
   * forget left behind, settling after a new one started, freed the
   * controls mid-request. A handler names its generation and only a
   * match clears; a close, a rescope and the forget name none and
   * always do. Says whether this call was the one that acted.
   */
  function setPending(on: boolean, owner?: number): boolean {
    if (on) pendingFor = generation;
    else if (owner !== undefined && owner !== pendingFor) return false;
    else pendingFor = null;
    pending = on;
    deps.onBusy?.(on);
    drawBound();
    return true;
  }

  /** Draw the Summarize bound: its button, and the three linked ends of it. */
  /**
   * `#2244`: the word after the hours field and its name say the unit it shows, and the field is
   * as wide as its value (`--discuss-hours-chars`, read by 22-discuss.css), so no value is cut.
   */
  function sayBoundUnit(hours: HTMLInputElement): void {
    const unit = maybe("discuss-hours-unit");
    if (unit !== null && unit.textContent !== boundUnit) unit.textContent = boundUnit;
    const label = boundUnit === "days" ? "Days since the bound" : "Hours since the bound";
    if (hours.getAttribute("aria-label") !== label) hours.setAttribute("aria-label", label);
    sizeBoundField(hours);
  }

  function sizeBoundField(hours: HTMLInputElement): void {
    const style = hours.style;
    if (style && typeof style.setProperty === "function") {
      style.setProperty("--discuss-hours-chars", String(String(hours.value || "").length));
    }
  }

  function drawBound(): void {
    const button = deps.byId("discuss-summarize") as HTMLButtonElement;
    const count = deps.byId("discuss-count") as HTMLInputElement;
    const hours = deps.byId("discuss-hours") as HTMLInputElement;
    const since = deps.byId("discuss-since") as HTMLInputElement;
    const none = previewUnread.length === 0;
    // `#1817`: the count/hours ends stay editable with nothing unread, so
    // any hour value can be typed before (or without) messages in range.
    count.disabled = pending;
    hours.disabled = pending;
    since.disabled = pending || none;
    if (none) {
      button.disabled = true;
      button.textContent = "Summarize";
      drawingBound = true;
      try {
        if (editingBoundInput !== count) count.value = boundOwner === "count" ? String(boundCount) : "0";
        if (editingBoundInput !== hours) {
          hours.value = boundOwner === "hours" && boundTyped !== null ? String(boundTyped) : "";
        }
        if (editingBoundInput !== since) since.value = "";
      } finally {
        drawingBound = false;
      }
      sayBoundUnit(hours);
      return;
    }
    const bound = currentBound();
    if (boundStartMs !== null) boundStartMs = bound.sinceMs;
    button.disabled = pending || bound.count === 0;
    drawingBound = true;
    try {
      // `#1817`: never rewrite the field being typed in (that rewrite was
      // the 1->2 jump); only the dependent ends follow. The owning end
      // shows its value exactly as committed, the other end follows.
      if (editingBoundInput !== count) {
        count.value = boundOwner === "count" ? String(boundCount) : String(bound.count);
      }
      if (editingBoundInput !== hours) {
        if (boundOwner === "hours" && boundTyped !== null) {
          hours.value = String(boundTyped);
        } else {
          const shown = formatBound(bound.sinceMs, nowMs());
          boundUnit = shown.unit;
          hours.value = shown.text;
        }
      }
      if (editingBoundInput !== since) {
        since.value = bound.sinceMs === null ? "" : hhmm(bound.sinceMs);
      }
    } finally {
      drawingBound = false;
    }
    sayBoundUnit(hours);
    // `#1382`: the button says only "Summarize"; the line beside it carries the bound.
    button.textContent = "Summarize";
  }

  /**
   * `#1843`: the uncovered line at the pane's foot — what no summary in
   * this scope covered since its first summary, and the cleanup for it.
   */
  function drawUncovered(): void {
    const line = maybe("discuss-uncovered");
    if (line === null || lastScope === null) return;
    const missed = uncoveredInScope(previewUnread, coverageOf(lastScope));
    line.hidden = missed === null || pending;
    if (missed === null) return;
    const when = new Date(missed.firstStartMs);
    const since = `${when.getMonth() + 1}/${when.getDate()}`;
    const text = maybe("discuss-uncovered-text");
    if (text) text.textContent = `${missed.ids.length} message${missed.ids.length === 1 ? "" : "s"} not included since ${since}`;
  }

  /** Read the scope's preview and offer its bound; no model is asked. */
  function previewFor(scope: DiscussScope, attempt = 0, askedGeneration?: number, landed = false, heldStands?: () => boolean): void {
    // `#3207`: `landed` is whether a preview of THIS opening has landed; a
    // first preview that timed out and retries must still reset the bound
    // (the previous scope's stands in the panel until one lands).
    // `#3202`: only the first attempt bumps the generation. A retry keeps
    // the opening's, so close, rescope and Summarize invalidate it and
    // the saved record read beside the opening is never discarded.
    const stands = heldStands ?? capture();
    if (!stands()) return;
    if (attempt === 0) generation += 1;
    const asked = askedGeneration ?? generation;
    if ((asked !== generation || !stands()) || (attempt > 0 && !isOpen())) return;
    lastScope = scope;
    deps.byId("discuss-scope").textContent = scope.label;
    setTitle(scope);
    if (attempt === 0) sayStatus("Checking what to summarize…");
    void deps.catchupPreview(scope.channelId, scope).then(
      (value) => {
        if ((asked !== generation || !stands()) || !isOpen()) return;
        const preview = asCatchupPreview(value);
        previewUnread = preview.unread;
        previewWindowCount = preview.window?.count ?? preview.unread.length;
        // A retry never resets a bound an end already owns: the reader may
        // have edited it while the page behind was fetched, and a covered
        // default stands for the same reason. Its count or start is read
        // over the grown unread set by `currentBound`.
        if (!landed || boundOwner === null) {
          boundCount = preview.unread.length;
          boundStartMs = null;
          boundOwner = null;
          boundHours = null;
          boundTyped = null;
          // `#1842`: with a prior summary in this scope, the default bound
          // starts where it ended, so repeated Summaries are contiguous.
          const coveredEnd = lastCoveredEnd(scope);
          if (coveredEnd !== null && preview.unread.length > 0) {
            boundStartMs = coveredEnd;
            boundOwner = "since";
          }
        }
        // `#3202`: the held bound draws and is usable at once; one page
        // behind it is re-previewed on a capped backoff, never by
        // immediate recursion, and the cap stops with honest words rather
        // than calling it blocked where the server did not.
        if (scope.threadId !== null && preview.fetch_pending === true) {
          drawBound();
          drawUncovered();
          if (attempt >= DISCUSS_PREVIEW_MAX_RETRIES || !deps.clock) {
            sayStatus(`Older messages are still being fetched. A summary covers what is held so far (${previewWindowCount} held).`);
            return;
          }
          sayStatus(`Fetching older messages… ${previewWindowCount} held so far.`);
          const delay = Math.min(
            DISCUSS_PREVIEW_RETRY_MAX_MS,
            DISCUSS_PREVIEW_RETRY_BASE_MS * 2 ** attempt,
          );
          deps.clock.setTimeout(() => { previewFor(scope, attempt + 1, asked, true, stands); }, delay);
          return;
        }
        if (preview.window?.fetch_blocked === true) {
          sayStatus(`${previewUnread.length} unread ready. Older messages could not be fetched, so a summary covers only what is held.`);
        } else if (scope.threadId !== null && preview.window?.truncated === true) {
          sayStatus(`${previewUnread.length} unread ready. Older messages are not held yet, so a summary covers only what is held.`);
        } else if (previewUnread.length === 0) {
          sayStatus("Nothing unread here.");
        } else {
          sayStatus(`${previewUnread.length} unread ready.`);
        }
        drawBound();
        drawUncovered();
      },
      (error: unknown) => {
        if ((asked !== generation || !stands()) || !isOpen()) return;
        // `#3207`: a timeout enters the same capped backoff as fetch_pending
        // (same cap, stated: each attempt may also spend the read bound);
        // HTTP errors stay terminal below. No clock: terminal words.
        if ((error as { timedOut?: boolean })?.timedOut && deps.clock &&
            attempt < DISCUSS_PREVIEW_MAX_RETRIES) {
          const delay = Math.min(DISCUSS_PREVIEW_RETRY_MAX_MS,
            DISCUSS_PREVIEW_RETRY_BASE_MS * 2 ** attempt);
          deps.clock.setTimeout(() => { previewFor(scope, attempt + 1, asked, landed, stands); }, delay);
          return;
        }
        if (landed) {
          // What was held still stands; only the re-check failed.
          sayError("Older messages could not be checked again, so a summary covers what is held.");
          return;
        }
        previewUnread = [];
        drawBound();
        drawUncovered();
        sayError(error instanceof Error ? error.message : String(error));
      },
    );
  }

  /** One catch-up for `scope` at the chosen bound; nothing starts another meanwhile. */
  function fetchFor(scope: DiscussScope, sinceMs: number | null, messageIds?: string[]): void {
    if (pending) return;
    // `#1501`: a new Summarize stops the summary it replaces, by its key.
    stopOwnReading();
    // `#1787`: the summary being replaced — kept whole so a failed ask puts
    // it back exactly as it stood, terms included.
    const previous = lastAnswer;
    const previousReadMs = readCreatedMs;
    const staleWasHidden = deps.byId("discuss-stale").hidden;
    readCreatedMs = 0;
    lastSinceMs = sinceMs;
    const stands = capture();
    if (!stands()) return;
    generation += 1;
    const asked = generation;
    lastScope = scope;
    lastAnswer = null;
    deps.byId("discuss-scope").textContent = scope.label;
    setTitle(scope);
    sayStatus("Reading…");
    deps.byId("discuss-answer").textContent = "";
    deps.byId("discuss-footer").hidden = true;
    deps.byId("discuss-stamp").textContent = "";
    deps.byId("discuss-stamp").hidden = true;
    deps.byId("discuss-retry").hidden = true;
    // `#1787`: nothing of the old answer presents as current while its
    // replacement is read — the banner waits, the terms stand marked.
    deps.byId("discuss-stale").hidden = true;
    markTermsStale();
    setPending(true);
    const body: CatchupRequestBody = { thread_id: scope.threadId, view: scope.view, since_ms: sinceMs, ...(messageIds && messageIds.length ? { message_ids: messageIds } : {}) };
    void deps.catchupPost(scope.channelId, body).then(
      (value) => {
        setPending(false, asked);
        if ((asked !== generation || !stands()) || !isOpen()) return;
        const answer = asCatchupAnswer(value);
        lastAnswer = answer;
        scopeAnswers.set(scopeKeyOf(scope), { scope, answer, readCreatedMs });
        const coveredTimes = previewUnread.filter((ref) => answer.unread_ids.includes(ref.id) && ref.at_ms !== null).map((ref) => ref.at_ms as number);
        recordCoverage(scope, sinceMs ?? (coveredTimes.length ? Math.min(...coveredTimes) : null), coveredTimes.length ? Math.max(...coveredTimes) : nowMs());
        drawUncovered();
        const unread = answer.window?.unread_count ?? answer.unread_ids.length;
        const count = answer.window?.count ?? answer.unread_ids.length;
        // `#1761`: a window cut short of the thread's start says so, visibly —
        // never a partial window presented as the whole.
        // `#2301` item 9 (R5): the status is short ("older not fetched"), and why, and what to
        // do about it, is behind its (i).
        if (answer.window?.truncated === true) {
          sayStatus(`Read ${unread} unread of ${count} · older not fetched`, DISCUSS_NEWEST_ONLY_DETAIL);
        } else {
          sayStatus(`Read ${unread} unread of ${count}`);
        }
        drawAnswer(answer, null);
        drawTerms(answer);
        drawFooter(answer, scope);
        const stampLine = formatStampLine(answer.stamp, answer);
        deps.byId("discuss-stamp").textContent = stampLine;
        deps.byId("discuss-stamp").hidden = stampLine === "";
        deps.byId("discuss-stale").hidden = true;
        recordFor(scope, true, stands);
      },
      (error: unknown) => {
        setPending(false, asked);
        if ((asked !== generation || !stands()) || !isOpen()) return;
        // `#1787`: a failed ask changes nothing — the summary it would have
        // replaced stands again whole, its terms unmarked.
        if (previous !== null) {
          lastAnswer = previous;
          readCreatedMs = previousReadMs;
          drawAnswer(previous, foldRecord);
          drawTerms(previous);
          drawFooter(previous, scope);
          const stampLine = formatStampLine(previous.stamp, previous);
          deps.byId("discuss-stamp").textContent = stampLine;
          deps.byId("discuss-stamp").hidden = stampLine === "";
          deps.byId("discuss-stale").hidden = staleWasHidden;
        }
        // A deployment with no summarizer refuses the same way every time: say the
        // hint and offer no retry, where a failed attempt gets its error and one.
        const refusal = discussRefusal(error);
        if (refusal?.standing) {
          sayError(refusal.hint);
          deps.byId("discuss-retry").hidden = true;
          deps.showError?.(refusal.hint);
          return;
        }
        const message = refusal ? refusal.hint : error instanceof Error ? error.message : String(error);
        sayError(message);
        deps.byId("discuss-retry").hidden = false;
        deps.showError?.(message);
      },
    );
  }

  /** Mark read, or put back, exactly the last answer's markable ids. */
  function mark(read: boolean): void {
    if (lastAnswer === null || marking) return;
    const ids = [...lastAnswer.markable_ids];
    if (ids.length === 0) return;
    const stands = capture();
    if (!stands()) return;
    marking = true;
    const ticket = ++markTicket;
    const readButton = deps.byId("discuss-mark-read") as HTMLButtonElement;
    const unreadButton = deps.byId("discuss-mark-unread") as HTMLButtonElement;
    readButton.disabled = true;
    unreadButton.disabled = true;
    const run = read ? deps.dismissMessages({ messages: ids }) : deps.restoreMessages(ids);
    void run.then(
      // `#3469` review: this was the one handler with no guard at all.
      // A Done write landing after the forget would announce "Marked
      // read" over a panel that holds nothing, show the stale error,
      // restrike ids the index no longer has, and — in the `finally` —
      // clear a newer mark's flag and free its buttons.
      () => { if (ticket === markTicket && stands()) deps.setStatus?.(read ? "Marked read." : "Marked unread."); },
      (error: unknown) => {
        if (ticket === markTicket && stands() && !credentialStale(error)) {
          deps.showError?.(error instanceof Error ? error.message : String(error));
        }
      },
    ).finally(() => {
      if (ticket !== markTicket || !stands()) return;
      marking = false;
      readButton.disabled = false;
      unreadButton.disabled = false;
      // `#1388` landing 1: the Discuss mark buttons move the strike at once.
      restrike(ids);
    });
  }

  /** The resize handle's keys: Left widens (the panel stands on the right), Right narrows. */
  const widthKeys: { readonly [key: string]: (() => number) | undefined } = {
    ArrowLeft: () => width + 16,
    ArrowRight: () => width - 16,
    PageUp: () => width + 64,
    PageDown: () => width - 64,
    Home: () => clampWidth(0),
    End: () => clampWidth(100000),
  };

  return {
    mount() {
      if (!mounted) {
        mounted = true;
        // The kept layout stands before anything opens, so a reopen is where it was left.
        try {
          applyStoredLayout();
        } catch {
          // A host without the panel yet draws it at the first open.
        }
        listening.listen(deps.byId("discuss-close"), "click", () => {
          generation += 1;
          stopOwnReading();
          if (pending) setPending(false);
          setOpen(false);
        });
        // `#2136`: the Discuss bar's summary search — a square icon in the
        // header row, a field under it, and hits that jump like citations.
        const searchToggle = maybe("discuss-search-toggle");
        if (searchToggle !== null) {
          listening.listen(searchToggle, "click", () => toggleSearch());
        }
        const searchInput = maybe("discuss-search-input");
        if (searchInput !== null) {
          listening.listen(searchInput, "input", () => drawSearchHits());
        }
        const searchResults = maybe("discuss-search-results");
        if (searchResults !== null) {
          listening.listen(searchResults, "click", (event) => answerTap(event, searchResults));
        }
        // `#1531 discuss-top-bar-slim-fixed`. No Read in the top bar: the
        // bottom toolbar's Read (`#read-aloud`) reads the summary on
        // screen whole when Discuss stands open with one; its own
        // Pause/Stop and pace stay the shared owner's (`#1501`).
        const toolbarRead = maybe("read-aloud");
        if (toolbarRead) {
          listening.listen(toolbarRead, "click", () => {
            readSummary();
          });
        }
        // `#1960`: Terms counts toward the Current toggle, so folding it
        // by hand restates the toggle's label.
        const termsBox = maybe("discuss-terms");
        if (termsBox !== null) {
          listening.listen(termsBox, "toggle", () => {
            if (currentToggleRefresh !== null) currentToggleRefresh();
          });
        }
        // The main composer's keys (`discuss-followup-composer`): the same Enter.
        const composerKeys = createComposerKeys({
          now: () => Date.now(),
          enterSends: () => deps.enterSends?.() ?? true,
        });
        const followupBox = deps.byId("discuss-followup");
        listening.listen(followupBox, "keydown", (event) => {
          composerKeys.onKey(event as never, () => sendFollowup(), followupBox);
        });
        listening.listen(followupBox, "beforeinput", (event) => composerKeys.noteInsertion(followupBox, event));
        listening.listen(followupBox, "input", (event) => composerKeys.noteInsertion(followupBox, event));
        listening.listen(followupBox, "input", () => {
          if (lastScope !== null) {
            deps.onFollowupTyped?.((followupBox as HTMLTextAreaElement).value, lastScope);
          }
        });
        // `#3319`: Send doesn't take focus, or the phone sheet resizes on the press.
        listening.listen(deps.byId("discuss-send"), "mousedown", (e: Event) => e.preventDefault());
        listening.listen(deps.byId("discuss-send"), "click", () => sendFollowup());
        // `#2301` item 7: the composer holds the focus while its box or its own buttons do
        // (a tap on its Send moves the focus there before the click, and the Send keeps its
        // dress through it); the flag goes when the focus leaves for anything else.
        const composerParts = [followupBox, maybe("discuss-send"), maybe("discuss-save-draft")]
          .filter((part): part is HTMLElement => part !== null);
        for (const part of composerParts) {
          listening.listen(part, "focusin", () => markComposing(isOpen()));
          listening.listen(part, "focusout", (event) => {
            const next = (event as FocusEvent).relatedTarget;
            markComposing(next != null && composerParts.includes(next as HTMLElement));
          });
        }
        listening.listen(deps.byId("discuss-update"), "click", () => {
          if (pending || lastScope === null) return;
          updateFor(lastScope);
        });
        const newSummaryButton = maybe("discuss-new-summary");
        if (newSummaryButton !== null) {
          listening.listen(newSummaryButton, "click", () => {
            if (pending || lastScope === null) return;
            if ((newSummaryButton as HTMLButtonElement).disabled) return;
            newSummaryFor(lastScope);
          });
        }
        listening.listen(deps.byId("discuss-retry"), "click", () => {
          if (lastScope !== null) fetchFor(lastScope, lastSinceMs);
        });
        listening.listen(deps.byId("discuss-uncovered-go"), "click", () => {
          if (pending || lastScope === null) return;
          const missed = uncoveredInScope(previewUnread, coverageOf(lastScope));
          if (missed === null) return;
          fetchFor(lastScope, missed.firstMissedMs, missed.ids);
        });
        // `#2301` item 9: the status's (i) opens and closes what the short status leaves out.
        const statusInfo = maybe("discuss-status-info");
        const statusDetail = maybe("discuss-status-detail");
        if (statusInfo !== null && statusDetail !== null) {
          listening.listen(statusInfo, "click", () => {
            statusDetail.hidden = !statusDetail.hidden;
            statusInfo.setAttribute("aria-expanded", String(!statusDetail.hidden));
          });
        }
        listening.listen(deps.byId("discuss-summarize"), "click", () => {
          if (pending || lastScope === null || previewUnread.length === 0) return;
          if (currentBound().count === 0) return;
          fetchFor(lastScope, currentBound().sinceMs);
        });
        // `#1817`: typing commits on input for the dependent end only; the
        // field being typed in keeps the owner's raw text and caret. Blur
        // ends the edit, and only then may the field be redrawn (an empty
        // or invalid text falls back to the bound). Arrow keys step the
        // field natively and arrive here as ordinary input events.
        const countInput = deps.byId("discuss-count") as HTMLInputElement;
        const hoursInput = deps.byId("discuss-hours") as HTMLInputElement;
        const sinceInput = deps.byId("discuss-since") as HTMLInputElement;
        for (const input of [countInput, hoursInput, sinceInput]) {
          listening.listen(input, "focus", () => { editingBoundInput = input; });
          listening.listen(input, "blur", () => {
            if (editingBoundInput === input) editingBoundInput = null;
            drawBound();
          });
        }
        listening.listen(countInput, "input", () => {
          if (drawingBound) return;
          editingBoundInput = countInput;
          const parsed = Number(countInput.value);
          if (countInput.value.trim() === "" || !Number.isFinite(parsed) || parsed < 0) return;
          boundOwner = "count";
          boundHours = null;
          boundTyped = null;
          boundCount = Math.trunc(parsed);
          boundStartMs = boundForCount(previewUnread, boundCount).sinceMs;
          drawBound();
        });
        listening.listen(hoursInput, "input", () => {
          if (drawingBound) return;
          editingBoundInput = hoursInput;
          sizeBoundField(hoursInput);
          const parsed = Number(hoursInput.value);
          if (hoursInput.value.trim() === "" || !Number.isFinite(parsed) || parsed <= 0) return;
          // `#2244`: typed in the unit the field shows (days past two days), held as hours.
          const typedHours = parsed * hoursPerUnit(boundUnit);
          const bound = boundForHours(previewUnread, typedHours, nowMs());
          boundOwner = "hours";
          boundHours = typedHours;
          boundTyped = parsed;
          boundCount = bound.count;
          boundStartMs = bound.sinceMs;
          drawBound();
        });
        listening.listen(sinceInput, "input", () => {
          if (drawingBound) return;
          editingBoundInput = sinceInput;
          boundOwner = "since";
          boundHours = null;
          boundTyped = null;
          boundCount = countSince(previewUnread, sinceInput.value);
          boundStartMs = boundForCount(previewUnread, boundCount).sinceMs;
          drawBound();
        });
        listening.listen(deps.byId("discuss-answer"), "click",
          (event) => answerTap(event, deps.byId("discuss-answer")));
        // `#1911`: citations in the timeline (earlier summaries, follow-up
        // turns) jump in this window too; without this they followed their
        // `target="_blank"` address into a new vibe-talk window.
        const timelineBox = maybe("discuss-timeline");
        if (timelineBox !== null) {
          listening.listen(timelineBox, "click", (event) => answerTap(event, timelineBox));
        }
        // `#2263 vibe-talk-discuss-split-pane`: the Latest pair's citations jump as the
        // timeline's do, and the timeline's header row is the boundary (drag, keys, fold).
        const latestBox = maybe("discuss-latest");
        if (latestBox !== null) {
          listening.listen(latestBox, "click", (event) => answerTap(event, latestBox));
        }
        split.mount((el, type, handler) => listening.listen(el, type, handler as never));
        listening.listen(deps.byId("discuss-mark-read"), "click", () => mark(true));
        listening.listen(deps.byId("discuss-mark-unread"), "click", () => mark(false));
        // `#1383`: the header's two layout toggles beside Close. Dock switches
        // overlay/docked (leaving fullscreen first); fullscreen switches
        // maximized on a desk and the sheet's full height on a phone.
        const dockToggle = maybe("discuss-dock-toggle");
        if (dockToggle) {
          listening.listen(dockToggle, "click", () => {
            applyMode(layoutMode === "docked" ? "overlay" : "docked", true);
          });
        }
        const fullToggle = maybe("discuss-full-toggle");
        if (fullToggle) {
          listening.listen(fullToggle, "click", () => {
            if (!deskLayout()) {
              applySheet(!sheetFull, true);
            } else if (layoutMode === "maximized") {
              applyMode(beforeFull, true);
            } else {
              beforeFull = layoutMode;
              applyMode("maximized", true);
            }
          });
        }
        listening.listen(panel(), "keydown", (event: KeyboardEvent) => {
          if (event.key !== "Escape") return;
          if (typeof event.preventDefault === "function") event.preventDefault();
          generation += 1;
          stopOwnReading();
          setOpen(false);
          const opener = maybe("discuss-open") as (HTMLElement & { focus?: (options?: unknown) => void }) | null;
          if (opener && typeof opener.focus === "function") opener.focus({ preventScroll: true });
        });
        const handle = maybe("discuss-resize");
        if (handle) {
          listening.listen(handle, "pointerdown", (event: PointerEvent) => {
            drag = { startX: event.clientX, startWidth: width };
            const holder = handle as HTMLElement & { setPointerCapture?: (id: number) => void };
            if (typeof holder.setPointerCapture === "function" && event.pointerId !== undefined) {
              try {
                holder.setPointerCapture(event.pointerId);
              } catch {
                // No pointer to hold: the move/up on the handle still follow a short drag.
              }
            }
            if (typeof event.preventDefault === "function") event.preventDefault();
          });
          listening.listen(handle, "pointermove", (event: PointerEvent) => {
            if (!drag) return;
            // Anchored right: dragging left widens, stored once at the end (up), as the split is.
            applyWidth(drag.startWidth + (drag.startX - event.clientX), false);
          });
          const endDrag = (): void => {
            if (!drag) return;
            drag = null;
            applyWidth(width, true);
          };
          listening.listen(handle, "pointerup", endDrag);
          listening.listen(handle, "pointercancel", endDrag);
          listening.listen(handle, "keydown", (event: KeyboardEvent) => {
            const next = widthKeys[event.key];
            if (!next) return;
            if (typeof event.preventDefault === "function") event.preventDefault();
            applyWidth(next(), true);
          });
          listening.listen(handle, "dblclick", () => applyWidth(defaultWidth(), true));
        }
        // `#1552 discuss-docked-height-drag`: the "Discuss agent" title bar
        // drags the docked (half-height) pane up and down. Pointer events
        // cover mouse, touch and pen; a press on a bar button never starts
        // a drag, and movement under 6px is a tap, not a drag. Capture is
        // taken only once the drag is real, so a tap still clicks its button.
        const head = maybe("discuss-head");
        if (head) {
          const isButton = (target: unknown): boolean => {
            const el = target as { tagName?: string; closest?: (s: string) => unknown } | null;
            if (!el) return false;
            if (String(el.tagName || "").toUpperCase() === "BUTTON") return true;
            try {
              return typeof el.closest === "function" && el.closest("button") !== null;
            } catch {
              return false;
            }
          };
          listening.listen(head, "pointerdown", (event: PointerEvent) => {
            if (sheetFull || isButton(event.target)) return;
            heightDrag = { startY: event.clientY, startPct: dockedHeight, moved: false };
          });
          listening.listen(head, "pointermove", (event: PointerEvent) => {
            if (!heightDrag) return;
            const dy = heightDrag.startY - event.clientY;
            if (!heightDrag.moved && Math.abs(dy) < 6) return;
            if (!heightDrag.moved) {
              heightDrag.moved = true;
              const holder = head as HTMLElement & { setPointerCapture?: (id: number) => void };
              if (typeof holder.setPointerCapture === "function" && event.pointerId !== undefined) {
                try {
                  holder.setPointerCapture(event.pointerId);
                } catch {
                  // No pointer to hold: move/up on the bar still follow.
                }
              }
            }
            if (typeof event.preventDefault === "function") event.preventDefault();
            const vh = viewportHeight();
            applyDockedHeight(heightDrag.startPct + (dy / vh) * 100, false);
          });
          const endHeightDrag = (): void => {
            if (!heightDrag) return;
            const moved = heightDrag.moved;
            heightDrag = null;
            if (moved) applyDockedHeight(snapDockedHeight(dockedHeight), true);
          };
          listening.listen(head, "pointerup", endHeightDrag);
          listening.listen(head, "pointercancel", endHeightDrag);
          listening.listen(head, "keydown", (event: KeyboardEvent) => {
            const step = event.key === "ArrowUp" ? 2 : event.key === "ArrowDown" ? -2
              : event.key === "PageUp" ? 10 : event.key === "PageDown" ? -10 : null;
            if (step !== null) {
              if (typeof event.preventDefault === "function") event.preventDefault();
              applyDockedHeight(dockedHeight + step, true);
            } else if (event.key === "Home") {
              if (typeof event.preventDefault === "function") event.preventDefault();
              applyDockedHeight(FALLBACK_MIN_DOCKED_HEIGHT, true);
            } else if (event.key === "End") {
              if (typeof event.preventDefault === "function") event.preventDefault();
              applyDockedHeight(FALLBACK_MAX_DOCKED_HEIGHT, true);
            }
          });
          listening.listen(head, "dblclick", (event: Event) => {
            if (isButton((event as PointerEvent).target)) return;
            applyDockedHeight(defaultDockedHeight(), true);
          });
        }
      }
      return {
        unmount() {
          mounted = false;
          drag = null;
          drawn.unmount();
          listening.unmount();
          // `#2301` item 7: no listener is left to clear the composer's flag.
          markComposing(false);
        },
      };
    },
    openWith(scope: DiscussScope) {
      // One capture for the whole open, taken first (`#3469`): the draft
      // offer below captures synchronously, and a preview whose capture
      // noticed the swap used to be followed by a record read taking a
      // fresh capture for the replacement. Both reads carry this one.
      const stands = capture();
      if (!stands()) return;
      // `#1841`: opening for another scope switches windows, as a rescope
      // does — the old scope's body never stands under the new title.
      if (lastScope === null || scopeKeyOf(lastScope) !== scopeKeyOf(scope)) {
        stashScopeAnswer();
        showStashedScope(scope);
      }
      try {
        applyStoredLayout();
      } catch {
        // No panel in this host yet: the open below says so, as before.
      }
      setOpen(true);
      deps.onDiscussOpened?.(scope);
      // Focus home on open, as the other panels put it: Close, without scrolling.
      const closer = maybe("discuss-close") as (HTMLElement & { focus?: (options?: unknown) => void }) | null;
      if (closer && typeof closer.focus === "function") closer.focus({ preventScroll: true });
      previewFor(scope, 0, undefined, false, stands);
      recordFor(scope, false, stands);
    },
    close() {
      stashScopeAnswer();
      generation += 1;
      stopOwnReading();
      if (pending) setPending(false);
      setOpen(false);
    },
    isOpen,
    setScopeLabel(label: string) {
      deps.byId("discuss-scope").textContent = label;
    },
    setScope(scope: DiscussScope) {
      deps.byId("discuss-scope").textContent = scope.label;
      setTitle(scope);
    },
    rescope(scope: DiscussScope) {
      // One capture for the switch, as the open holds one (`#3469`): the
      // same-scope shortcut and the draft offer included.
      const stands = capture();
      if (!stands()) return;
      // `#1841`: switching scope is switching Discuss windows. Stash the
      // outgoing scope's state, then show the incoming scope's own — its
      // stashed summary, or a blank body the preview and saved record may
      // fill for this scope only. `previewFor` bumps the generation, so a
      // late answer for the outgoing scope is dropped, never drawn here.
      if (lastScope !== null && scopeKeyOf(lastScope) === scopeKeyOf(scope)) {
        previewFor(scope, 0, undefined, false, stands);
        recordFor(scope, false, stands);
        return;
      }
      stashScopeAnswer();
      stopOwnReading();
      if (pending) setPending(false);
      showStashedScope(scope);
      deps.onDiscussOpened?.(scope);
      previewFor(scope, 0, undefined, false, stands);
      recordFor(scope, false, stands);
    },
    invalidate() {
      generation += 1;
    },
    snapshot() {
      if (lastScope === null || lastAnswer === null) return null;
      return { scope: lastScope, answer: lastAnswer };
    },
    restoreAnswer(scope: DiscussScope, answer: CatchupAnswer) {
      // As the open (`#3469`): the draft offer below captures, and the
      // answer this scope is holding isn't drawn over a forget it ran.
      const stands = capture();
      if (!stands()) return;
      generation += 1;
      if (pending) setPending(false);
      // `#1497`: the restored summary answers to the last named record only
      // where that record was for this scope (read before the scope moves).
      const restoredRecord = lastScope !== null && lastScope.channelId === scope.channelId && lastScope.threadId === scope.threadId
        ? lastFoldRecord
        : null;
      stashScopeAnswer();
      lastScope = scope;
      lastAnswer = answer;
      scopeAnswers.set(scopeKeyOf(scope), { scope, answer, readCreatedMs });
      try {
        applyStoredLayout();
      } catch {
        // No panel in this host yet: the open below says so, as before.
      }
      setOpen(true);
      deps.onDiscussOpened?.(scope);
      if (!stands()) return;
      deps.byId("discuss-scope").textContent = scope.label;
      setTitle(scope);
      const unread = answer.window?.unread_count ?? answer.unread_ids.length;
      const count = answer.window?.count ?? answer.unread_ids.length;
      sayStatus(`Read ${unread} unread of ${count}`);
      drawAnswer(answer, restoredRecord);
      drawTerms(answer);
      drawFooter(answer, scope);
      const stampLine = formatStampLine(answer.stamp, answer);
      deps.byId("discuss-stamp").textContent = stampLine;
      deps.byId("discuss-stamp").hidden = stampLine === "";
      deps.byId("discuss-retry").hidden = true;
    },
    width: () => width,
    setWidth(px: unknown) {
      applyWidth(px, true);
    },
    dockedHeight: () => dockedHeight,
    setDockedHeight(pct: unknown) {
      applyDockedHeight(pct, true);
    },
    sheetFull: () => sheetFull,
    setSheetFull(full: boolean) {
      applySheet(full, true);
    },
    mode: () => layoutMode,
    setMode(mode: DiscussLayoutMode) {
      applyMode(mode, true);
    },
    dropToPartialForLink,
    refreshStrikes(ids?: readonly string[]) {
      restrike(ids);
    },
    readSummary,
    forget(): void {
      // Every guard moves before anything clears (`#3469` review). The
      // generation alone turns away the update, the new summary, the
      // follow-up, the record, Summarize — whose failure would put the
      // previous summary back whole — and the preview's retry timer,
      // which checks it on entry however many retries it had left.
      // The mark and the read reports carry their own, above.
      generation += 1;
      credentialEpoch += 1;
      markTicket += 1;
      stopOwnReading();
      lastScope = null;
      lastAnswer = null;
      scopeAnswers.clear();
      searchTimeline = [];
      drawn.unmount();
      // Clearing the DOM alone wouldn't release the index: it holds the
      // detached bullets and citation links by message id until an
      // event happens to touch each one.
      strikeIndex.replace("answer", null);
      strikeIndex.replace("timeline", null);
      // This panel's copies only. The device keeps the coverage and
      // the folds, which are the reader's, and `coverageOf` and
      // `keptFoldsFor` read them back on the next open.
      coverageByScope.clear();
      foldRecord = null;
      foldOpen = new Set();
      lastFoldRecord = null;
      currentToggleRefresh = null;
      readCreatedMs = 0;
      readKey = null;
      summaryReadActive = false;
      marking = false;
      previewUnread = [];
      previewWindowCount = 0;
      boundCount = 0;
      boundStartMs = null;
      boundOwner = null;
      boundHours = null;
      boundUnit = "hours";
      boundTyped = null;
      editingBoundInput = null;
      drawingBound = false;
      lastSinceMs = null;
      drag = null;
      heightDrag = null;
      split.forget();
      // `clearScopeBody` isn't enough here: it leaves the footer links,
      // the covers line, the stale and uncovered words, the terms
      // heading, the status, the search hits and both header toggles
      // standing, because a scope switch redraws them at once and a
      // forget doesn't.
      const clear = (id: string): HTMLElement | null => {
        const el = maybe(id);
        if (el !== null) { el.replaceChildren(); el.textContent = ""; }
        return el;
      };
      const hide = (id: string): void => {
        const el = maybe(id);
        if (el !== null) el.hidden = true;
      };
      clear("discuss-answer");
      clear("discuss-timeline");
      clear("discuss-links");
      clear("discuss-terms-list");
      clear("discuss-terms-summary");
      clear("discuss-search-results");
      clear("discuss-search-status");
      clear("discuss-scope");
      const title = maybe("discuss-title");
      if (title !== null) title.textContent = "Discuss: main channel";
      for (const id of ["discuss-current-covers", "discuss-stamp", "discuss-stale-text",
        "discuss-uncovered-text", "discuss-unmarkable"]) {
        const el = clear(id);
        if (el !== null) el.hidden = true;
      }
      const latest = clear("discuss-latest");
      if (latest !== null) latest.hidden = true;
      for (const id of ["discuss-footer", "discuss-retry", "discuss-stale", "discuss-uncovered",
        "discuss-timeline-section"]) hide(id);
      for (const id of ["discuss-terms", "discuss-processed"]) {
        const el = maybe(id) as (HTMLElement & { open?: boolean }) | null;
        if (el !== null) {
          el.hidden = true;
          el.open = false;
          el.removeAttribute("data-stale");
        }
      }
      const covers = maybe("discuss-covers");
      if (covers !== null) covers.textContent = "Other messages processed:";
      for (const id of ["discuss-current-head", "discuss-timeline-head"]) {
        const head = maybe(id);
        if (head === null) continue;
        for (const kid of Array.from(head.children as unknown as ArrayLike<HTMLElement>)) {
          if (String((kid as HTMLElement).className ?? "").includes("discuss-toggle")) {
            head.removeChild(kid as never);
          }
        }
      }
      // The controls a request may have left mid-flight, the stale
      // banner's reasons included: they describe a summary that's gone.
      for (const id of ["discuss-update", "discuss-new-summary", "discuss-mark-read", "discuss-mark-unread"]) {
        const button = maybe(id) as HTMLButtonElement | null;
        if (button !== null) {
          button.disabled = false;
          button.title = "";
          button.removeAttribute("aria-disabled");
        }
      }
      if (maybe("discuss-status") !== null) sayStatus("");
      // The box clears rather than carrying one scope's question into
      // the next, and says nothing to the draft owner about it: that
      // owner already holds the draft keyed by scope from the moment
      // it was typed, so the reader's words are still theirs to get back.
      const box = maybe("discuss-followup") as HTMLTextAreaElement | null;
      if (box !== null) {
        box.value = "";
        box.readOnly = false;
      }
      const send = maybe("discuss-send") as HTMLButtonElement | null;
      if (send !== null) {
        send.disabled = false;
        send.textContent = "Send";
      }
      const root = maybe("discuss-panel");
      if (root !== null) root.removeAttribute("data-composing");
      // Pending last among the controls, so the bound it redraws is the
      // empty one and the entry points free up over a cleared panel.
      try {
        setPending(false);
      } catch {
        // A host without the bound still forgets; pending is already off.
      }
      // Not `close()`, which stashes the answer on its way out.
      try {
        setOpen(false);
      } catch {
        // No panel in this host: nothing stood open to close.
      }
    },
  };
}
