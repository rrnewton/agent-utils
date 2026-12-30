// The full-screen glossary (`#2233 vibe-talk-glossary-popup`): every known term, alphabetical, with a
// search field, opened by the Glossary button of the glossary popover — the same button whether the
// popover shows a WTF? answer or a tapped, already-defined term.
//
// THE CONTAINER. `#glossary-panel` stands beside `#discuss-panel` in `#screen-main` and is drawn by
// Discuss's own full-screen rules (22-discuss.css): the full sheet on a phone, the maximized panel on
// a desk, with Discuss's slim head. It stands above an open Discuss and never touches it.
//
// A MODAL. While it is up nothing under it takes a tap, a key or the focus: everything beside it, up to
// the body, is inert (`inertBeside`, the Recently-dismissed pop-out's rule, `#351 settings-polish`), the
// page's key dispatch stands down (`pageCovered` in web/src/app/keyboard.ts), and Tab goes round its own
// stops. Escape, its X and the phone's Back close it (`menu:glossary` in view/shell/navigation.ts),
// and the focus goes back to what opened the popover. Nothing under it moves: closing gives back
// exactly what was there, an open Discuss included, at the same scroll position.
//
// TEXT ONLY. Learned entries are model output: the term, the definition and the source label go in
// through `textContent`, never as markup, and a source becomes a link only when it is one of the
// server's in-app message addresses (`?…&m=<ref>`, routed through the page's jump), a fetched
// document's key (opened in Documents), or an `https` definition site a coding agent cited
// (`#3455`, checked again here and opened in a new tab). Anything else is shown as plain words.
//
// `#3462 wtf-grounding-page`: a row says whether the standing meaning's dependencies hold, in the
// server's verdict rather than one rebuilt here, because a term nobody defined isn't in this list
// for the page to find. The popover carries the checked dependencies themselves.
//
// `#2234 vibe-talk-glossary-term-index` (not built here) adds label rows and a per-term mentions
// index on these same rows: each row is one `GlossaryTerm`, keyed by its normalized term
// (`data-term`). `#3456 dated-glossary-definitions` gives each row its dated meanings, its
// pending proposals and first seen, which is the same conversation: the index will list the
// mentions, while these rows already say which meaning stood for each of them.

import { deepLinkRefFrom } from "../../foundation/index.ts";
import type { MessageLinkRef } from "../../foundation/index.ts";
import { createListening } from "../dom/index.ts";
import type { ElementById } from "../dom/index.ts";

/** A glossary source link, wherever one stands. */
export interface GlossarySource { kind: string; href: string; label: string }

/** One dated meaning of a term (`#3456`). */
export interface GlossaryMeaning {
  definition: string;
  source: GlossarySource | null;
  origin: string;
  from_ms: number | null;
  from_date: string | null;
  start_known: boolean;
  until_ms: number | null;
  until_date: string | null;
  /** Whether until_ms is a definition date, not a recording; absent from an older server. */
  until_known?: boolean;
  dependencies?: string[];
  uses?: number;
}

/** A proposed redefinition nobody has decided. */
export interface GlossaryProposal {
  definition: string | null;
  source: GlossarySource | null;
  signals: string[];
  requires_person: boolean;
}

/** One dependency the server checked (`#3462`). */
export interface GlossaryDependency {
  term: string;
  status: string;
  reason: string | null;
  origin: string | null;
  definition: string | null;
  source: GlossarySource | null;
  depth: number;
}

/** Whether a definition's dependencies hold, over a bounded closure (`#3462`). */
export interface GlossaryGrounding {
  status: string;
  reason: string | null;
  dependencies: GlossaryDependency[];
  unattempted: number;
  at_ms: number | null;
}

const GROUNDING_STATUSES = new Set(["grounded", "dangling", "unattempted"]);

/**
 * A grounding verdict the page may show, or null where the server sent none it can trust the shape
 * of. An older server sends no field at all, which is "wasn't checked" and never "holds"; a
 * status this page doesn't know gets the same answer, since guessing at a newer verdict's meaning
 * is exactly how a dangling definition would read as understood.
 */
export function glossaryGroundingOf(value: unknown): GlossaryGrounding | null {
  if (!value || typeof value !== "object") return null;
  const held = value as Record<string, unknown>;
  if (typeof held.status !== "string" || !GROUNDING_STATUSES.has(held.status)) return null;
  const dependencies: GlossaryDependency[] = [];
  for (const one of Array.isArray(held.dependencies) ? held.dependencies : []) {
    if (!one || typeof one !== "object") continue;
    const dep = one as Record<string, unknown>;
    if (typeof dep.term !== "string" || !dep.term
      || typeof dep.status !== "string" || !GROUNDING_STATUSES.has(dep.status)) continue;
    dependencies.push({
      term: dep.term,
      status: dep.status,
      reason: typeof dep.reason === "string" ? dep.reason : null,
      origin: typeof dep.origin === "string" ? dep.origin : null,
      definition: typeof dep.definition === "string" ? dep.definition : null,
      source: dep.source && typeof dep.source === "object" ? dep.source as GlossarySource : null,
      depth: typeof dep.depth === "number" && Number.isFinite(dep.depth) && dep.depth >= 1
        ? Math.floor(dep.depth) : 1,
    });
  }
  return {
    status: held.status,
    reason: typeof held.reason === "string" ? held.reason : null,
    dependencies,
    unattempted: typeof held.unattempted === "number" && Number.isFinite(held.unattempted)
      ? Math.max(0, Math.floor(held.unattempted)) : 0,
    at_ms: typeof held.at_ms === "number" && Number.isFinite(held.at_ms) ? held.at_ms : null,
  };
}

/**
 * Why a dependency doesn't hold, in words a reader can act on. A missing definition says
 * none stood for it rather than that the glossary hasn't got one: under an old message the
 * term may well be defined today, and it's the date the check couldn't satisfy.
 */
export function glossaryDependencyNote(dependency: GlossaryDependency): string {
  if (dependency.status === "grounded") return "holds";
  switch (dependency.reason) {
    case "no_definition": return "no definition stood for it";
    case "inaccessible_source": return "the server can't still link its source";
    case "cycle": return "part of a circle of definitions";
    case "missing_dependency": return "a term it leans on doesn't hold";
    case "closure_bound": return "its own dependencies weren't checked";
    case "usage_only": return "used in messages, never defined there";
    case "lookup_error": return "its lookup failed";
    default: return dependency.status === "unattempted" ? "wasn't checked" : "doesn't hold";
  }
}

/**
 * The verdict's own sentence. It says "not grounded" outright rather than leaving the reader to
 * read it off the rows, and an unfinished check never borrows the grounded wording.
 */
export function glossaryGroundingNote(grounding: GlossaryGrounding): string {
  if (grounding.status === "grounded") {
    return grounding.dependencies.length
      ? "Grounded — the terms it leans on all hold."
      : "Grounded — this definition names no glossary terms.";
  }
  if (grounding.status === "unattempted") {
    return "Not fully checked — this request stopped at its dependency bound, so the rest is unattempted.";
  }
  switch (grounding.reason) {
    case "inaccessible_source":
      return "Not grounded — the server can't still link this definition's source.";
    case "cycle":
      return "Not grounded — these definitions lean on each other in a circle.";
    case "no_definition":
      return "Not grounded — no definition stands for this term.";
    default:
      return "Not grounded — a term this definition leans on doesn't hold.";
  }
}

/** The short badge a verdict wears, or nothing where it holds. */
export function glossaryGroundingBadge(grounding: GlossaryGrounding | null): string {
  if (!grounding || grounding.status === "grounded") return "";
  return grounding.status === "unattempted" ? "Not fully checked" : "Not grounded";
}

/** One term a Daily run couldn't call understood (`#3457`). */
export interface GlossaryUnderstandingTerm {
  term: string;
  occurrences: number;
  unknown: boolean;
  origin: string | null;
  status: string;
  reason: string | null;
  in_warmup: boolean | null;
}

/** One Daily run in the authenticated drill-down (`#3457`). */
export interface GlossaryUnderstandingRun {
  day: string;
  period_start_ms: number;
  period_end_ms: number;
  outcome: string;
  truncated: boolean;
  measurement: string;
  unknowns_source: string;
  extractor: string;
  attribution: string;
  shown_messages: number;
  unknown_terms: number;
  candidates: number;
  terms: GlossaryUnderstandingTerm[];
  terms_omitted: number;
}

/** What this channel's recent Daily runs couldn't understand. */
export interface GlossaryUnderstanding {
  days: number;
  runs: GlossaryUnderstandingRun[];
  torn_lines: number;
}

function understandingCount(value: unknown): number | null {
  return typeof value === "number" && Number.isFinite(value) && value >= 0
    ? Math.floor(value) : null;
}

/**
 * A drill-down the page may show, or null where the server sent none it can trust the shape of
 * (`#3457`). An older server has no route at all, and a half-read answer mustn't draw as a week
 * with fewer unknown words than the records hold, so one malformed run refuses the whole section
 * rather than quietly leaving itself out.
 */
export function glossaryUnderstandingOf(value: unknown): GlossaryUnderstanding | null {
  if (!value || typeof value !== "object") return null;
  const held = value as Record<string, unknown>;
  const days = understandingCount(held.days);
  const torn = understandingCount(held.torn_lines);
  if (days === null || days < 1 || torn === null || !Array.isArray(held.runs)) return null;
  const runs: GlossaryUnderstandingRun[] = [];
  for (const one of held.runs) {
    if (!one || typeof one !== "object") return null;
    const run = one as Record<string, unknown>;
    const strings = ["day", "outcome", "measurement", "unknowns_source", "extractor", "attribution"];
    if (strings.some((key) => typeof run[key] !== "string")
      || typeof run.truncated !== "boolean" || !Array.isArray(run.terms)) return null;
    const counts = ["shown_messages", "unknown_terms", "candidates", "terms_omitted"]
      .map((key) => understandingCount(run[key]));
    if (counts.some((count) => count === null)
      || typeof run.period_start_ms !== "number" || !Number.isFinite(run.period_start_ms)
      || typeof run.period_end_ms !== "number" || !Number.isFinite(run.period_end_ms)) return null;
    const terms: GlossaryUnderstandingTerm[] = [];
    for (const item of run.terms) {
      if (!item || typeof item !== "object") return null;
      const term = item as Record<string, unknown>;
      const occurrences = understandingCount(term.occurrences);
      if (typeof term.term !== "string" || !term.term || occurrences === null
        || typeof term.unknown !== "boolean" || typeof term.status !== "string"
        || !(term.origin === null || typeof term.origin === "string")
        || !(term.reason === null || typeof term.reason === "string")
        || !(term.in_warmup === null || typeof term.in_warmup === "boolean")) return null;
      terms.push({
        term: term.term,
        occurrences,
        unknown: term.unknown,
        origin: term.origin as string | null,
        status: term.status,
        reason: term.reason as string | null,
        in_warmup: term.in_warmup as boolean | null,
      });
    }
    runs.push({
      day: run.day as string,
      period_start_ms: run.period_start_ms,
      period_end_ms: run.period_end_ms,
      outcome: run.outcome as string,
      truncated: run.truncated,
      measurement: run.measurement as string,
      unknowns_source: run.unknowns_source as string,
      extractor: run.extractor as string,
      attribution: run.attribution as string,
      shown_messages: counts[0]!,
      unknown_terms: counts[1]!,
      candidates: counts[2]!,
      terms,
      terms_omitted: counts[3]!,
    });
  }
  return { days, runs, torn_lines: torn };
}

/** A run's outcome in the reader's words (`#3457`). */
export function glossaryUnderstandingRunLabel(run: GlossaryUnderstandingRun): string {
  if (run.outcome === "empty") return "Empty, nothing substantive held";
  if (run.outcome === "quiet_unproven") return "Quiet, unproven";
  if (run.outcome !== "summarised") return run.outcome;
  const measurement = run.measurement === "capped" ? "unknown list capped, no rate"
    : run.measurement === "unreported" ? "no unknown heading, no rate"
      : "unknowns reported";
  return `Summarised${run.truncated ? ", truncated" : ""}, ${measurement}`
    + (run.unknowns_source ? ` (${run.unknowns_source})` : "");
}

/** Why one term needs attention, in words (`#3457`). */
export function glossaryUnderstandingTermNote(term: GlossaryUnderstandingTerm): string {
  const status = ({

    reported_unknown_defined: "defined, but the model still reported it unknown",
    dangling: "not grounded",
    capped: "learning ran out of budget",
    ineligible: "too long to look up",
    unmeasured_no_unknown_heading: "unmeasured, the summary carried no unknown heading",
  } as Record<string, string>)[term.status] ?? term.status.replaceAll("_", " ");
  const parts = [status];
  if (term.reason) parts.push(term.reason.replaceAll("_", " "));
  parts.push(`${term.occurrences} shown ${term.occurrences === 1 ? "occurrence" : "occurrences"}`);
  if (term.in_warmup === true) parts.push("reached the warm-up");
  if (term.in_warmup === false) parts.push("missed the warm-up");
  return parts.join(" · ");
}

/** One known term as `GET /api/v1/glossary/terms` serves it. */
export interface GlossaryTerm {
  term: string;
  definition: string;
  source: GlossarySource | null;
  origin: string;
  case_sensitive?: boolean;
  /** Dated meanings, oldest first; absent from an older server. */
  meanings?: GlossaryMeaning[];
  proposals?: GlossaryProposal[];
  first_seen?: { at_ms: number; source: GlossarySource } | null;
  latest_seen?: { at_ms: number; source: GlossarySource } | null;
  /** Whether the standing meaning's dependencies hold (`#3462`); absent from an older server. */
  grounding?: GlossaryGrounding | null;
}

const GLOSSARY_MONTHS = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/**
 * A glossary date in words. A date an answer named is shown as written, since converting its
 * midnight into the reader's zone would move it to yesterday for half the world; an instant is
 * the reader's own day for it.
 */
export function glossaryDateLabel(atMs: number | null | undefined, date?: string | null): string {
  const named = /^(\d{4})-(\d{2})-(\d{2})$/.exec(String(date ?? ""));
  if (named) return `${GLOSSARY_MONTHS[Number(named[2]) - 1]} ${Number(named[3])}, ${named[1]}`;
  if (typeof atMs !== "number" || !Number.isFinite(atMs)) return "";
  const at = new Date(atMs);
  return `${GLOSSARY_MONTHS[at.getMonth()]} ${at.getDate()}, ${at.getFullYear()}`;
}

/**
 * The meaning that stood at `atMs`, and whether the message predates the first definition this
 * server holds. Reviewed entries carry one undated meaning, so they win at every date here as
 * they do on the server; a term from an older server has only its standing definition, which is
 * offered without a date rather than withheld.
 */
export function glossaryMeaningAt(
  entry: GlossaryTerm,
  atMs: number | null,
): { meaning: GlossaryMeaning; beforeFirst: boolean } | null {
  const meanings = Array.isArray(entry.meanings) ? entry.meanings.filter((one) => one && typeof one.definition === "string") : [];
  if (!meanings.length) return null;
  if (atMs === null || !Number.isFinite(atMs)) return { meaning: meanings[meanings.length - 1]!, beforeFirst: false };
  let held: GlossaryMeaning | null = null;
  for (const meaning of meanings) {
    if (meaning.from_ms === null || meaning.from_ms <= atMs) held = meaning;
  }
  return held ? { meaning: held, beforeFirst: false } : { meaning: meanings[0]!, beforeFirst: true };
}

/**
 * What the popover says about the date, or nothing where the date adds nothing. An old message
 * is told it's reading an earlier meaning, a message older than every definition is told that
 * too, and a meaning bounded only by when recording started never reads as a definition date.
 * A learned meaning with no date at all says so: silence there read exactly as a reviewed
 * gloss does, and it's the one meaning the server can't place against a message at all.
 */
export function glossaryMeaningNote(entry: GlossaryTerm, atMs: number | null): string {
  const held = glossaryMeaningAt(entry, atMs);
  if (!held || held.meaning.origin === "reviewed") return "";
  const { meaning, beforeFirst } = held;
  const from = glossaryDateLabel(meaning.from_ms, meaning.from_date);
  // A clamped replacement is bounded by when somebody filed it, and
  // calling that a redefinition date would spend the honesty the
  // store kept. An older server sends no flag, so the next meaning's
  // own start answers where the list holds it.
  const meanings = entry.meanings ?? [];
  const untilKnown = meaning.until_known ?? meanings[meanings.indexOf(meaning) + 1]?.start_known ?? false;
  if (!from) {
    const until = meaning.until_ms !== null && meaning.until_ms !== undefined
      ? glossaryDateLabel(meaning.until_ms, meaning.until_date) : "";
    const newer = !until ? "" : untilKnown
      ? ` A newer meaning stands from ${until}.`
      : ` A newer meaning was recorded ${until}; when it took over wasn't kept.`;
    return (atMs !== null
      ? "This learned meaning carries no date, so the server can't say it stood when this message was written."
      : "This learned meaning carries no date; when it was recorded wasn't kept.") + newer;
  }
  if (beforeFirst) {
    return meaning.start_known
      ? `First defined ${from}, after this message.`
      : `Recorded ${from}; earlier history wasn't kept, so this may not be what it meant here.`;
  }
  if (meaning.until_ms !== null && meaning.until_ms !== undefined) {
    const until = glossaryDateLabel(meaning.until_ms, meaning.until_date);
    return untilKnown
      ? `What it meant when this message was written. Redefined ${until}.`
      : `What it meant when this message was written. A newer meaning was recorded ${until}; when it took over wasn't kept.`;
  }
  if (meanings.length > 1 && from) {
    return meaning.start_known ? `Redefined ${from}.` : `This meaning was recorded ${from}; earlier history wasn't kept whole.`;
  }
  if (!meaning.start_known && from && atMs !== null) {
    return `Recorded ${from}; earlier history wasn't kept.`;
  }
  return "";
}

/** Where `entry` links in `text`: exact case when marked, else case-insensitive. */
export function glossaryMatchAt(text: string, entry: Pick<GlossaryTerm, "term" | "case_sensitive">, lower = text.toLowerCase()): number {
  return entry.case_sensitive
    ? text.indexOf(entry.term.trim().split(/\s+/).filter(Boolean).join(" "))
    : lower.indexOf(normalizeGlossaryTerm(entry.term));
}

/** Where a glossary source may take the reader: a message, a document, an outside site, or nowhere. */
export type GlossarySourceTarget =
  | { kind: "message"; href: string; ref: MessageLinkRef }
  | { kind: "document"; key: string }
  | { kind: "link"; href: string }
  | null;

/** What the glossary popup asks of the page. */
export interface GlossaryPanelDependencies {
  byId<K extends keyof ElementById>(id: K): ElementById[K];
  /** The known terms, fresh from the server; rejects when they could not be read. */
  loadTerms(): Promise<GlossaryTerm[]>;
  /**
   * What this channel's recent Daily runs couldn't understand (`#3457`), or null where the
   * server sent none it can trust. Absent where no drill-down is wired at all.
   */
  loadUnderstanding?(): Promise<GlossaryUnderstanding | null>;
  /** Open a fetched document by key in the Documents view. */
  openDocument(key: string): void;
  /** Jump to a message through the page's link-jump path (Discuss's citations take the same one). */
  jumpToMessage(ref: MessageLinkRef): void;
  /** The back gesture's entries follow what is open. */
  scheduleBackSync?(): void;
  hiddenNorms?(): Set<string>;
  unhide?(term: string): void;
  captureCredential?(): () => boolean;
}

/** The glossary popup's commands. */
export interface GlossaryPanel {
  /** Open it; scrolled to `term`'s entry and marked when given, and the focus back to `returnFocus` on close. */
  open(options?: { term?: string | null; returnFocus?: HTMLElement | null }): void;
  /** Close it, giving the focus back when `refocus` (the default); whether it was open. */
  close(refocus?: boolean): boolean;
  isOpen(): boolean;
  /** `#2714`: redraw an open glossary after a hide/unhide. */
  refresh(): void;
  /**
   * The credential is gone (`#3469` review): the popup closes and its terms go
   * whole, in memory and in the hidden list `close()` deliberately keeps for a
   * reopen, with the current term, the count and the search words. A load
   * already on the wire draws and says nothing when it settles, and nothing
   * is read again here. Which terms the reader hid isn't this module's and
   * stands where it was kept.
   */
  forget(): void;
  unmount(): void;
}

/** A term as the server compares terms: words joined by one space, lower case. */
export function normalizeGlossaryTerm(term: string): string {
  return String(term ?? "").split(/\s+/).filter(Boolean).join(" ").toLowerCase();
}

/** Alphabetical, as a reader expects: case and accents aside, digits by value; one entry per term. */
export function sortGlossaryTerms(terms: readonly GlossaryTerm[]): GlossaryTerm[] {
  const seen = new Set<string>();
  const unique: GlossaryTerm[] = [];
  for (const entry of terms) {
    if (!entry || typeof entry.term !== "string") continue;
    const norm = normalizeGlossaryTerm(entry.term);
    if (!norm || seen.has(norm)) continue;
    seen.add(norm);
    unique.push(entry);
  }
  return unique.sort((a, b) => {
    const order = a.term.localeCompare(b.term, undefined, { sensitivity: "base", numeric: true });
    return order !== 0 ? order : a.term < b.term ? -1 : a.term > b.term ? 1 : 0;
  });
}

/** The letter heading an entry stands under: its first letter, accents aside, or "#" for anything else. */
export function glossaryLetter(term: string): string {
  const first = String(term ?? "").trim().normalize("NFD").replace(/[\u0300-\u036f]/g, "").charAt(0).toUpperCase();
  return /^[A-Z]$/.test(first) ? first : "#";
}

/**
 * What the search keeps of sorted `terms`: those whose term holds `query`, then those only whose
 * definition does, each in alphabetical order. Case and runs of spaces aside; an empty query keeps all.
 */
export function filterGlossaryTerms(
  terms: readonly GlossaryTerm[],
  query: string,
): { termMatches: GlossaryTerm[]; definitionMatches: GlossaryTerm[] } {
  const wanted = normalizeGlossaryTerm(query);
  if (!wanted) return { termMatches: [...terms], definitionMatches: [] };
  const termMatches: GlossaryTerm[] = [];
  const definitionMatches: GlossaryTerm[] = [];
  for (const entry of terms) {
    if (normalizeGlossaryTerm(entry.term).includes(wanted)) termMatches.push(entry);
    else if (normalizeGlossaryTerm(entry.definition).includes(wanted)) definitionMatches.push(entry);
  }
  return { termMatches, definitionMatches };
}

/**
 * Where a source may take the reader, checked: a message source only when its address is the server's
 * in-app shape (`?…&m=<provider>:<channel>:<message>[:<thread>]`), a document source by its key, which
 * is opened in Documents and never put in an address, and a link source only when it's `https` with a
 * host and no credentials in front of it, which is the server's own rule run again here. A
 * `javascript:` address or an outside URL dressed as a message source is still no target.
 */
export function glossarySourceTarget(source: GlossaryTerm["source"] | undefined): GlossarySourceTarget {
  if (!source || typeof source !== "object") return null;
  const href = typeof source.href === "string" ? source.href.trim() : "";
  if (!href) return null;
  if (source.kind === "document") {
    // A document's key (`github:<repo>@<ref>:<path>`, `paste:<id>`), never an address: it is only ever
    // asked of the documents route, never followed, so any key but one carrying control characters stands.
    if (/[\u0000-\u001f\u007f]/.test(href) || href.length > 2048) return null;
    return { kind: "document", key: href };
  }
  if (source.kind === "link") {
    if (href.length > 512 || !/^https:\/\/[^\/?#@\s]+(?:[\/?#][^\s[\]<>`|]*)?$/.test(href) || /[^\x21-\x7e]/.test(href)) return null;
    return { kind: "link", href };
  }
  if (source.kind !== "message" || !href.startsWith("?")) return null;
  const params = new URLSearchParams(href.slice(1));
  const ref = deepLinkRefFrom(params.get("m") ?? "");
  if (ref === null) return null;
  return {
    kind: "message",
    href,
    ref: { service: ref.provider, channel: ref.channel, message: ref.message, thread: ref.thread },
  };
}

/** The words an entry's origin is shown as: reviewed by a person, or learned by a WTF? lookup. */
export function glossaryOriginLabel(origin: string): string {
  if (origin === "reviewed") return "Reviewed";
  if (origin === "dynamic") return "Learned";
  return "";
}

/** Whether `node` is `root` or inside it (the fixture DOM has no `contains`). */
function within(node: unknown, root: unknown): boolean {
  for (let at = node as { parentNode?: unknown } | null; at; at = (at.parentNode ?? null) as { parentNode?: unknown } | null) {
    if (at === root) return true;
  }
  return false;
}

/** Whether `node` or anything around it up to `root` is hidden. */
function hiddenWithin(node: HTMLElement, root: HTMLElement): boolean {
  for (let at: HTMLElement | null = node; at && at !== root; at = at.parentNode as HTMLElement | null) {
    if (at.hidden) return true;
  }
  return false;
}

/**
 * Make everything on the page but `node` inert: each element beside it, and beside every element around
 * it, up to the body; what it made inert is returned for the close to give back, and an element already
 * inert is left to whatever made it so. What stands in the flow outside `#screen-main` (the top bar,
 * the dock) is dimmed too (`data-under-dim`, 02-body.css), so no control a tap cannot reach looks as if
 * it could be pressed; what floats is covered by the popup or left as it is. The Recently-dismissed
 * pop-out's rule (`inertAround`, view/settings/dismissed.ts), kept here so each modal owns its own.
 */
function inertBeside(node: Element, screen: Element | null): Element[] {
  const made: Element[] = [];
  let beyond = false;
  for (let at = node; at !== document.body && at.parentNode; at = at.parentNode as Element) {
    if (at === screen) beyond = true;
    const parent = at.parentNode as Element;
    for (const beside of Array.from(parent.children ?? [])) {
      if (beside === at || beside.hasAttribute("inert")) continue;
      beside.setAttribute("inert", "");
      if (beyond && !floats(beside)) beside.setAttribute("data-under-dim", "");
      made.push(beside);
    }
  }
  return made;
}

/** Whether `node` is taken out of the flow (it floats over the screen rather than standing beside it). */
function floats(node: Element): boolean {
  if (typeof window.getComputedStyle !== "function") return false;
  const position = window.getComputedStyle(node).position;
  return position === "absolute" || position === "fixed";
}

/** Mount the full-screen glossary over `#glossary-panel`. */
export function createGlossaryPanel(deps: GlossaryPanelDependencies): GlossaryPanel {
  const { listen, unmount } = createListening();
  const panel = () => deps.byId("glossary-panel");
  const search = () => deps.byId("glossary-panel-search");
  const list = () => deps.byId("glossary-panel-list");

  let terms: GlossaryTerm[] = [];
  let understanding: GlossaryUnderstanding | null = null;
  let understandingState: "none" | "loading" | "ready" | "failed" =
    deps.loadUnderstanding ? "loading" : "none";
  let state: "loading" | "ready" | "failed" = "loading";
  let current: string | null = null;
  let returnFocus: HTMLElement | null = null;
  let madeInert: Element[] = [];
  let generation = 0;

  function element<K extends keyof HTMLElementTagNameMap>(tag: K, className: string, text?: string): HTMLElementTagNameMap[K] {
    const made = document.createElement(tag);
    made.className = className;
    if (text !== undefined) made.textContent = text;
    return made;
  }

  function sourceLine(source: GlossaryTerm["source"], prefix = "Source: ", className = "glossary-entry-source"): HTMLElement | null {
    if (!source || typeof source !== "object") return null;
    const label = String(source.label ?? "").trim() || "source";
    const line = element("p", className);
    line.append(document.createTextNode(prefix));
    const target = glossarySourceTarget(source);
    if (target && target.kind === "message") {
      const link = element("a", "glossary-entry-link", label);
      link.setAttribute("href", target.href);
      link.setAttribute("data-glossary-source", "message");
      line.append(link);
    } else if (target && target.kind === "link") {
      const link = element("a", "glossary-entry-link", label);
      link.setAttribute("href", target.href);
      link.setAttribute("target", "_blank");
      link.setAttribute("rel", "noopener noreferrer");
      line.append(link);
    } else if (target && target.kind === "document") {
      const button = element("button", "glossary-entry-link", label);
      button.setAttribute("type", "button");
      button.setAttribute("data-glossary-source", "document");
      button.setAttribute("data-glossary-doc", target.key);
      line.append(button);
    } else {
      line.append(element("span", "glossary-entry-source-text", label));
    }
    return line;
  }

  function entryRow(entry: GlossaryTerm): HTMLElement {
    const norm = normalizeGlossaryTerm(entry.term);
    const row = element("li", norm === current ? "glossary-entry glossary-entry-current" : "glossary-entry");
    row.setAttribute("data-term", norm);
    if (norm === current) row.setAttribute("aria-current", "true");
    const head = element("p", "glossary-entry-head");
    head.append(element("span", "glossary-entry-term", entry.term));
    const origin = glossaryOriginLabel(entry.origin);
    if (origin) {
      const badge = element("span", "glossary-entry-badge", origin);
      badge.setAttribute("data-origin", entry.origin);
      head.append(document.createTextNode(" "), badge);
    }
    // `#3462`: the standing verdict beside the origin, so a row whose
    // source moved or whose words lean on a term nobody defined isn't
    // listed as though it were settled. A grounded row needs no badge;
    // its line below says so where a reader looks for it.
    const grounding = glossaryGroundingOf(entry.grounding);
    const groundingBadge = glossaryGroundingBadge(grounding);
    if (grounding && groundingBadge) {
      const badge = element("span", "glossary-entry-badge glossary-entry-grounding-badge", groundingBadge);
      badge.setAttribute("data-grounding", grounding.status);
      head.append(document.createTextNode(" "), badge);
    }
    if (deps.hiddenNorms?.().has(norm)) {
      const badge = element("span", "glossary-entry-badge", "Hidden");
      const button = element("button", "secondary glossary-entry-unhide", "Unhide");
      button.setAttribute("type", "button");
      button.setAttribute("aria-label", `Unhide ${entry.term}`);
      button.addEventListener("click", () => deps.unhide?.(entry.term));
      head.append(document.createTextNode(" "), badge, document.createTextNode(" "), button);
    }
    row.append(head);
    row.append(element("p", "glossary-entry-definition", String(entry.definition ?? "")));
    const line = sourceLine(entry.source);
    if (line) row.append(line);
    if (grounding) {
      const checked = element("p", "glossary-entry-grounding", glossaryGroundingNote(grounding));
      checked.setAttribute("data-grounding", grounding.status);
      row.append(checked);
    }
    // `#3456`: the dated history under the standing meaning. Text only, as
    // the definition is, because every word here is model output or a
    // label a message carried.
    const meanings = Array.isArray(entry.meanings) ? entry.meanings : [];
    const currentMeaning = meanings[meanings.length - 1];
    if (currentMeaning && currentMeaning.origin !== "reviewed" && !currentMeaning.start_known && meanings.length === 1) {
      const recorded = glossaryDateLabel(currentMeaning.from_ms, currentMeaning.from_date);
      row.append(element("p", "glossary-entry-history", recorded
        ? `Recorded ${recorded}; earlier history wasn't kept.`
        : "This learned meaning carries no date; when it was recorded wasn't kept."));
    }
    for (const [at, meaning] of meanings.slice(0, -1).entries()) {
      const untilKnown = meaning.until_known ?? meanings[at + 1]?.start_known ?? false;
      const started = glossaryDateLabel(meaning.from_ms, meaning.from_date);
      const span = `${started || "undated"}${started && !meaning.start_known ? " (recording started)" : ""} – ${glossaryDateLabel(meaning.until_ms, meaning.until_date)}${untilKnown ? "" : " (newer meaning recorded)"}`;
      row.append(element("p", "glossary-entry-history", `Earlier, ${span}: ${meaning.definition}`));
      const earlier = sourceLine(meaning.source);
      if (earlier) row.append(earlier);
    }
    if (entry.first_seen) {
      const latest = entry.latest_seen && entry.latest_seen.at_ms !== entry.first_seen.at_ms
        ? ` · latest ${glossaryDateLabel(entry.latest_seen.at_ms)}`
        : "";
      // The first use links its message, checked as every source is.
      const seen = sourceLine(entry.first_seen.source,
        `First seen ${glossaryDateLabel(entry.first_seen.at_ms)}${latest} · `, "glossary-entry-history");
      row.append(seen ?? element("p", "glossary-entry-history",
        `First seen ${glossaryDateLabel(entry.first_seen.at_ms)}${latest}`));
    }
    for (const proposal of Array.isArray(entry.proposals) ? entry.proposals : []) {
      row.append(element("p", "glossary-entry-history",
        proposal.definition
          ? `Proposed redefinition, not accepted${proposal.requires_person ? " (a person decides)" : ""}: ${proposal.definition}`
          : "This gloss may be stale; nobody has proposed a sourced replacement yet."));
      const proposed = sourceLine(proposal.source);
      if (proposed) row.append(proposed);
    }
    return row;
  }

  function group(heading: string, entries: readonly GlossaryTerm[]): HTMLElement[] {
    const title = element("h3", "glossary-letter", heading);
    const rows = element("ul", "glossary-entries");
    for (const entry of entries) rows.append(entryRow(entry));
    return [title, rows];
  }

  function say(words: string, retry = false): void {
    const line = deps.byId("glossary-panel-state");
    line.textContent = words;
    line.hidden = words === "";
    deps.byId("glossary-panel-retry").hidden = !retry;
  }

  /**
   * The authenticated drill-down (`#3457`): what this channel's recent Daily runs couldn't
   * understand, named here because the daily page's aggregate carries no term names at all. Text
   * only throughout, since every term is channel text or model output. A missing route or a failed
   * read says so where it stands and never takes the glossary down with it.
   */
  function understandingSection(): HTMLElement[] {
    if (understandingState === "none") return [];
    // Folded by default: the reader opened a glossary, often at a
    // term, and a week of runs shouldn't push that term off the
    // screen. One press opens the ledger where it stands.
    const section = element("details", "glossary-understanding");
    section.append(element("summary", "glossary-understanding-summary",
      "What Daily didn't understand"));
    if (understandingState === "loading") {
      section.append(element("p", "glossary-understanding-note", "Loading recent Daily runs…"));
      return [section];
    }
    if (understandingState === "failed" || !understanding) {
      section.append(element("p", "glossary-understanding-note",
        "Recent Daily runs couldn't be read here. The glossary below still stands."));
      return [section];
    }
    section.append(element("p", "glossary-understanding-note",
      `The last ${understanding.days} ET days in this channel, newest first. `
      + "These names stay behind your sign-in; the daily measurements page carries counts alone."
      + (understanding.torn_lines ? ` ${understanding.torn_lines} record lines didn't parse.` : "")));
    if (!understanding.runs.length) {
      section.append(element("p", "glossary-understanding-note",
        "No data: no Daily run ended in this window. That isn't a week everything was understood."));
      return [section];
    }
    for (const run of understanding.runs) {
      const box = element("div", "glossary-understanding-run");
      box.setAttribute("data-day", run.day);
      box.setAttribute("data-outcome", run.outcome);
      const head = element("p", "glossary-understanding-head");
      head.append(element("span", "glossary-entry-term", run.day));
      head.append(document.createTextNode(` ${glossaryUnderstandingRunLabel(run)}`));
      box.append(head);
      box.append(element("p", "glossary-understanding-note",
        `${run.shown_messages} shown messages, ${run.candidates} candidates, `
        + `${run.unknown_terms} unknown terms kept`
        + (run.attribution ? ` · ${run.attribution}` : "")
        + ` · ${run.extractor}`));
      if (!run.terms.length) {
        box.append(element("p", "glossary-understanding-note",
          run.outcome === "summarised"
            ? "No term needs attention in this run."
            // Pending extraction may well have answered (#3457);
            // the attribution above says who, and what this run
            // has none of is a summary to judge terms against.
            : run.attribution === "no model answered"
              ? "No model answered, so this run judged no terms."
              : "No summary stood, so this run judged no terms."));
      } else {
        const rows = element("ul", "glossary-entries glossary-understanding-terms");
        for (const term of run.terms) {
          const row = element("li", "glossary-entry glossary-understanding-term");
          row.setAttribute("data-status", term.status);
          const termHead = element("p", "glossary-entry-head");
          termHead.append(element("span", "glossary-entry-term", term.term));
          if (term.unknown) {
            const badge = element("span", "glossary-entry-badge", "Reported unknown");
            termHead.append(document.createTextNode(" "), badge);
          }
          if (term.origin) {
            const badge = element("span", "glossary-entry-badge",
              term.origin === "reviewed" ? "Reviewed" : "Learned");
            badge.setAttribute("data-origin", term.origin === "reviewed" ? "reviewed" : "dynamic");
            termHead.append(document.createTextNode(" "), badge);
          }
          row.append(termHead);
          row.append(element("p", "glossary-entry-history", glossaryUnderstandingTermNote(term)));
          rows.append(row);
        }
        box.append(rows);
        if (run.terms_omitted) {
          box.append(element("p", "glossary-understanding-note",
            `${run.terms_omitted} more terms need attention past the ones shown.`));
        }
      }
      section.append(box);
    }
    return [section];
  }

  function render(): void {
    const box = list();
    const count = deps.byId("glossary-panel-count");
    if (state === "loading") {
      box.replaceChildren();
      count.textContent = "";
      say("Loading the glossary…");
      return;
    }
    if (state === "failed") {
      box.replaceChildren();
      count.textContent = "";
      say("Couldn't load the glossary. Check the connection and try again.", true);
      return;
    }
    const total = terms.length;
    if (total === 0) {
      box.replaceChildren(...understandingSection());
      count.textContent = "No terms";
      say("No glossary entries yet. Select words in a message and press WTF? to learn one.");
      return;
    }
    const query = String(search().value ?? "");
    const { termMatches, definitionMatches } = filterGlossaryTerms(terms, query);
    const shown = termMatches.length + definitionMatches.length;
    const noun = total === 1 ? "term" : "terms";
    count.textContent = normalizeGlossaryTerm(query) ? `${shown} of ${total} ${noun}` : `${total} ${noun}`;
    if (shown === 0) {
      box.replaceChildren();
      say(`No terms match “${query.trim()}”.`);
      return;
    }
    say("");
    // A search is a search of the glossary, so the drill-down stands
    // only where the reader hasn't typed one.
    const parts: HTMLElement[] = normalizeGlossaryTerm(query) ? [] : understandingSection();
    if (normalizeGlossaryTerm(query)) {
      if (termMatches.length) {
        const rows = element("ul", "glossary-entries");
        for (const entry of termMatches) rows.append(entryRow(entry));
        parts.push(rows);
      }
      if (definitionMatches.length) parts.push(...group("In definitions", definitionMatches));
    } else {
      let letter = "";
      let bucket: GlossaryTerm[] = [];
      for (const entry of termMatches) {
        const at = glossaryLetter(entry.term);
        if (at !== letter && bucket.length) {
          parts.push(...group(letter, bucket));
          bucket = [];
        }
        letter = at;
        bucket.push(entry);
      }
      if (bucket.length) parts.push(...group(letter, bucket));
    }
    box.replaceChildren(...parts);
  }

  /** Bring the marked entry to the popup's middle, moving only the popup's own scroll. */
  function showCurrent(): void {
    if (!current) return;
    const row = Array.from(list().querySelectorAll("li")).find((one) => one.getAttribute("data-term") === current);
    if (!row) return;
    const box = panel();
    const rowRect = row.getBoundingClientRect();
    const boxRect = box.getBoundingClientRect();
    const delta = rowRect.top - boxRect.top - Math.max(0, (boxRect.height - rowRect.height) / 2);
    if (Number.isFinite(delta) && delta !== 0) box.scrollTop = Math.max(0, box.scrollTop + delta);
  }

  async function load(): Promise<void> {
    const stands = deps.captureCredential?.() ?? (() => true);
    if (!stands()) return;
    const mine = ++generation;
    state = "loading";
    understanding = null;
    understandingState = deps.loadUnderstanding ? "loading" : "none";
    render();
    // Beside the terms, never in front of them: an older server has
    // no drill-down route, and its refusal mustn't cost the reader
    // the glossary they opened.
    const drilldown = deps.loadUnderstanding
      ? deps.loadUnderstanding().then(
        (held) => held,
        () => null,
      )
      : Promise.resolve(null);
    try {
      const fresh = await deps.loadTerms();
      if (mine !== generation || !stands()) return;
      terms = sortGlossaryTerms(Array.isArray(fresh) ? fresh : []);
      state = "ready";
    } catch {
      if (mine !== generation || !stands()) return;
      state = "failed";
    }
    render();
    showCurrent();
    const held = await drilldown;
    if (mine !== generation || !stands()) return;
    understanding = held;
    understandingState = deps.loadUnderstanding ? (held ? "ready" : "failed") : "none";
    render();
    showCurrent();
  }

  function deskLayout(): boolean {
    const width = document.documentElement?.clientWidth ?? 0;
    return width === 0 || width >= 900;
  }

  function isOpen(): boolean {
    return !panel().hidden;
  }

  function open(options: { term?: string | null; returnFocus?: HTMLElement | null } = {}): void {
    const wasOpen = isOpen();
    current = options.term ? normalizeGlossaryTerm(options.term) : null;
    if (!wasOpen) returnFocus = options.returnFocus ?? null;
    search().value = "";
    const box = panel();
    box.scrollTop = 0;
    box.hidden = false;
    if (!wasOpen) {
      const screen = document.getElementById("screen-main");
      madeInert = inertBeside(box, screen);
    }
    // A desk types at once; a phone's keyboard would cover half the list, so there the focus goes to
    // the popup itself and the search field is one tap away.
    const focusTarget = deskLayout() ? search() : box;
    if (typeof focusTarget.focus === "function") focusTarget.focus({ preventScroll: true });
    deps.scheduleBackSync?.();
    void load();
  }

  function close(refocus = true): boolean {
    if (!isOpen()) return false;
    generation += 1;
    panel().hidden = true;
    // The page behind it back first: an inert element cannot take the focus.
    for (const node of madeInert) {
      node.removeAttribute("inert");
      node.removeAttribute("data-under-dim");
    }
    madeInert = [];
    const back = returnFocus;
    returnFocus = null;
    current = null;
    if (refocus && back && !back.hidden && typeof back.focus === "function") back.focus({ preventScroll: true });
    deps.scheduleBackSync?.();
    return true;
  }

  /** The popup's Tab stops in order: what can take the focus and is shown. */
  function stops(): HTMLElement[] {
    const root = panel();
    const found: HTMLElement[] = [];
    const walk = (node: HTMLElement): void => {
      for (const kid of Array.from(node.children ?? []) as HTMLElement[]) {
        if (kid.hidden) continue;
        const tag = String(kid.tagName || "").toUpperCase();
        if ((tag === "BUTTON" || tag === "INPUT" || (tag === "A" && kid.getAttribute("href"))) && !hiddenWithin(kid, root)) {
          found.push(kid);
        }
        walk(kid);
      }
    };
    walk(root);
    return found;
  }

  listen<MouseEvent>(deps.byId("glossary-panel-close"), "click", () => close());
  listen<MouseEvent>(deps.byId("glossary-panel-retry"), "click", () => void load());
  listen<Event>(search(), "input", () => {
    current = null;
    render();
  });
  listen<MouseEvent>(list(), "click", (event) => {
    for (let at = (event?.target ?? null) as HTMLElement | null; at && at !== (list() as unknown); at = at.parentNode as HTMLElement | null) {
      const kind = typeof at.getAttribute === "function" ? at.getAttribute("data-glossary-source") : null;
      if (kind === "document") {
        event?.preventDefault?.();
        const key = at.getAttribute("data-glossary-doc") || "";
        close(false);
        if (key) deps.openDocument(key);
        return;
      }
      if (kind === "message") {
        event?.preventDefault?.();
        const target = glossarySourceTarget({ kind: "message", href: at.getAttribute("href") || "", label: "" });
        close(false);
        if (target && target.kind === "message") deps.jumpToMessage(target.ref);
        return;
      }
    }
  });
  listen<KeyboardEvent>(document, "keydown", (event) => {
    if (!isOpen()) return;
    if (event.key === "Escape") {
      // Taken here, so the page's own Escape (which stands down while the popup covers it) never
      // goes on to close what is under it.
      if (typeof event.preventDefault === "function") event.preventDefault();
      if (typeof event.stopPropagation === "function") event.stopPropagation();
      close();
      return;
    }
    if (event.key !== "Tab") return;
    const all = stops();
    if (!all.length) return;
    const focused = document.activeElement;
    const at = all.indexOf(focused as HTMLElement);
    const inside = within(focused, panel());
    let next: HTMLElement | null = null;
    if (!inside || at < 0) next = event.shiftKey ? all[all.length - 1]! : all[0]!;
    else if (event.shiftKey && at === 0) next = all[all.length - 1]!;
    else if (!event.shiftKey && at === all.length - 1) next = all[0]!;
    if (next) {
      if (typeof event.preventDefault === "function") event.preventDefault();
      next.focus({ preventScroll: true });
    }
  });

  function forget(): void {
    // The generation first: a load still on the wire then finds itself another
    // credential's, whether it answers with terms or with a stale refusal the
    // panel would otherwise word as "Couldn't load the glossary".
    generation += 1;
    // Closed without the focus going back: what opened it stood in a list the
    // same forget is clearing, and `close` is what gives the page behind the
    // popup its taps and keys back. Already closed, it does nothing and the
    // blanking below is the whole of it.
    close(false);
    terms = [];
    understanding = null;
    understandingState = deps.loadUnderstanding ? "loading" : "none";
    state = "loading";
    current = null;
    returnFocus = null;
    list().replaceChildren();
    deps.byId("glossary-panel-count").textContent = "";
    // The search words go with the list they were typed against; opening the
    // popup has always started them empty, so nothing the reader kept is lost.
    search().value = "";
    say("");
    panel().scrollTop = 0;
  }

  return { open, close, isOpen, refresh() { if (isOpen()) render(); }, forget, unmount };
}
