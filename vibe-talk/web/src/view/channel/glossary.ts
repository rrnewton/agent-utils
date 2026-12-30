// WTF glossary lookup (`#2156 vibe-talk-wtf-glossary-lookup`): the WTF? button left of the
// Quoted reply chip, the popover it opens, and the glossary links known terms render as.
// `#2231 vibe-talk-selection-strip-atomic`. This view never shows, hides or places the button: the
// quoting view's `drawSelectionChip` shows it with the strip, in the same call and frame as Quoted
// reply and the X, so the strip paints as one object. Learned entries are popover-only: they
// are stored by the server, shown here and linked below, and never fed to the Discuss warm-up.
// `#2233 vibe-talk-glossary-popup`. The popover's Glossary button, the same one for a WTF? answer and
// for a tapped defined term, opens the full-screen glossary (glossarypanel.ts). `#3456
// dated-glossary-definitions`: a tapped term is glossed by the meaning that stood when its message
// was written, and the popover says so where the date changes the answer. `#3462
// wtf-grounding-page`: the popover also says whether that definition's dependencies hold, in the
// server's bounded closure — a dangling term's link, popover and panel row all read as not
// grounded, and a check nobody ran never borrows the grounded wording.

import type { MessageLinkRef } from "../../foundation/index.ts";
import { createListening, documentLeftFromRect, documentTopFromRect, visibleBand } from "../dom/index.ts";
import { setHiddenIfChanged } from "../dom/index.ts";
import type { ElementById } from "../dom/index.ts";
import {
  createGlossaryPanel, glossaryDependencyNote, glossaryGroundingNote, glossaryGroundingOf, glossaryMatchAt,
  glossaryUnderstandingOf,
  glossaryMeaningAt, glossaryMeaningNote, glossaryOriginLabel, glossarySourceTarget,
} from "./glossarypanel.ts";
import { rowMessages } from "./rows.ts";
import type {
  GlossaryDependency, GlossaryGrounding, GlossaryTerm, GlossaryUnderstanding,
} from "./glossarypanel.ts";

export type { GlossaryTerm } from "./glossarypanel.ts";

/** `#2714`: the synced hidden-display-terms key (server `SYNCED_KEYS` too). */
export const GLOSSARY_HIDDEN_KEY = "vibe-talk.voice.glossary-hidden";

/** What the glossary view asks of the page. */
export interface GlossaryDependencies {
  byId<K extends keyof ElementById>(id: K): ElementById[K];
  api(path: string, options?: { method?: string; body?: unknown }): Promise<unknown>;
  selectedChannelId(): string;
  glossaryAvailable(): boolean;
  /** The ids of a row's message or messages, or none (`idsOf`). */
  idsOf(row: Element | null | undefined): string[];
  /** Open a fetched document by key in the Documents view. */
  openDocument(key: string): void;
  /** Whether the page's token scope is known (a refused token reads nothing). */
  tokenKnown(): boolean;
  /** `#2233`. Jump to a message through the page's link-jump path (a glossary source tap). */
  jumpToMessage(ref: MessageLinkRef): void;
  /** `#2233`. The back gesture's entries follow what is open. */
  scheduleBackSync?(): void;
  /** `#2714`: device storage; the settings sync mirrors the synced key. */
  storage?(): { getItem(key: string): string | null; setItem(key: string, value: string): void };
  captureCredential?(): () => boolean;
}

/** The glossary view's commands. */
export interface GlossaryView {
  /** Fetch the known terms and link them in the lists. */
  refreshTerms(): Promise<void>;
  /** `#2233`. Whether the full-screen glossary is up. */
  panelOpen(): boolean;
  /** `#2233`. Close the full-screen glossary (Back's `menu:glossary`); whether it was open. */
  closePanel(): boolean;
  /** `#2714`: another device hid/unhid a term (settings live frame). */
  applyHiddenTerms(): void;
  /**
   * The credential is gone (`#3469` review): the terms and the full-screen
   * glossary go whole, the popover is blanked rather than only hidden, the
   * links come off the lists, and the agent check stops where it stands
   * instead of re-asking every fifteen seconds under the next token.
   * `termsAskedFor` goes too, or the same channel would never load again.
   * The terms the reader hid are theirs and stand, in Settings as in
   * storage, and nothing is asked again here.
   */
  forget(): void;
  /** Take down the listeners this mount added. */
  unmount(): void;
}

// Placement edge in CSS pixels (kept literal: the page constants census
// in tests/js/page covers named tunables, and this is not one).

function normalize(term: string): string {
  return term.split(/\s+/).filter(Boolean).join(" ").toLowerCase();
}

/** Mount the WTF? button, popover and glossary linking. */
export function createGlossaryView(deps: GlossaryDependencies): GlossaryView {
  const { listen, unmount } = createListening();
  let terms: GlossaryTerm[] = [];
  let byNorm = new Map<string, GlossaryTerm>();
  let termsChannel = "";
  // Which credential's glossary this is (`#3469` review). The central client
  // discards an answer that was on the wire when the credential went, but the
  // agent check's next ask hadn't gone out yet, and neither had the term
  // refresh behind a lookup or a delete: each would go out fresh, possibly
  // under the next token, for words from a message nobody holds any more.
  // Every run here captures this and checks it after each answer and before
  // each further ask; the forget moves it before it clears anything.
  let generation = 0;
  const capture = (): (() => boolean) => deps.captureCredential?.() ?? (() => true);
  let anchor: { top: number; left: number; bottom: number } | null = null;
  // `#2233`. The known term the popover shows (null while it looks up or found nothing), and what
  // opened the popover: the full-screen glossary opens at that term and gives the focus back there.
  let popoverTerm: string | null = null;
  let popoverOpener: HTMLElement | null = null;
  /** The message the popover's source line names, where it names one (`#2273`). */
  let popoverSource: MessageLinkRef | null = null;
  // `#3462`: which popover a dated grounding check belongs to. A tap draws the definition from
  // the term list at once and asks the server about that instant behind it, so a slow answer for
  // a term the reader has already left mustn't land under the next one.
  let popoverToken = 0;
  let hiddenList: string[] = [];
  const hiddenNorms = () => new Set(hiddenList.map(normalize));
  function readHidden(): string[] {
    try {
      const parsed: unknown = JSON.parse(deps.storage?.().getItem(GLOSSARY_HIDDEN_KEY) ?? "[]");
      if (!Array.isArray(parsed)) return [];
      const seen = new Set<string>();
      return parsed.filter((one): one is string => {
        if (typeof one !== "string" || !normalize(one) || seen.has(normalize(one))) return false;
        seen.add(normalize(one));
        return true;
      });
    } catch { return []; }
  }
  function renderHiddenSettings(): void {
    const list = deps.byId("glossary-hidden-list");
    deps.byId("glossary-hidden-state").textContent = hiddenList.length
      ? "These words are not underlined in messages. Their definitions stay in the glossary."
      : "No hidden glossary words.";
    list.replaceChildren(...hiddenList.map((term) => {
      const row = document.createElement("li");
      row.className = "glossary-hidden-row";
      const word = document.createElement("span");
      word.className = "glossary-hidden-word";
      word.textContent = term;
      const button = document.createElement("button");
      button.type = "button";
      button.className = "secondary";
      button.textContent = "Unhide";
      button.setAttribute("aria-label", `Unhide ${term}`);
      button.addEventListener("click", () => unhideTerm(term));
      row.append(word, button);
      return row;
    }));
  }
  function applyHiddenToLists(): void {
    const hidden = hiddenNorms();
    for (const id of ["discord-log", "pinned-log"]) {
      const root = document.getElementById(id);
      if (!root) continue;
      for (const button of Array.from(root.querySelectorAll(".glossary-term"))) {
        if (hidden.has(normalize(button.getAttribute("data-glossary-term") || button.textContent || ""))) {
          button.replaceWith(document.createTextNode(button.textContent || ""));
        }
      }
      linkTermsIn(root);
    }
    renderHiddenSettings();
    panel.refresh();
  }
  function writeHidden(next: string[]): boolean {
    const value = JSON.stringify(next);
    // The server's per-value limit, in bytes: refused whole, never truncated.
    if (new TextEncoder().encode(value).length > 64 * 1024) return false;
    try { deps.storage?.().setItem(GLOSSARY_HIDDEN_KEY, value); } catch { return false; }
    hiddenList = next;
    applyHiddenToLists();
    return true;
  }
  function unhideTerm(term: string): void {
    writeHidden(hiddenList.filter((one) => normalize(one) !== normalize(term)));
  }

  const wtf = () => deps.byId("selection-chip-wtf");
  const popover = () => deps.byId("glossary-popover");

  function placePopover(): void {
    const box = popover();
    if (!anchor) return;
    const size = box.getBoundingClientRect();
    const width = Number(size.width) || 300;
    const height = Number(size.height) || 120;
    const viewWidth = (document.documentElement && document.documentElement.clientWidth) || 0;
    const band = visibleBand(window);
    const viewHeight = band.bottom;
    const left = Math.max(8, Math.min(anchor.left, viewWidth - 8 - width));
    // `#2188 vibe-talk-wtf-popover-below-chip`. Below the chip it spawned from, never over it: when the
    // WTF? chip stands, the popover starts under the chip (and under the selection), whichever is lower.
    const chipButton = wtf();
    const chipRect = chipButton && !chipButton.hidden ? chipButton.getBoundingClientRect() : null;
    let top = anchor.bottom + 8;
    if (chipRect) top = Math.max(top, chipRect.bottom + 8);
    if (top + height > viewHeight - 8) {
      // No room below: above the selection, and still never over the chip.
      const aboveFrom = chipRect ? Math.min(anchor.top, chipRect.top) : anchor.top;
      top = Math.max(band.top + 8, aboveFrom - height - 8);
    }
    box.style.left = `${Math.round(documentLeftFromRect(band, left))}px`;
    box.style.top = `${Math.round(documentTopFromRect(band, top))}px`;
  }

  /**
   * What the popover may say about a definition's dependencies (`#3462`). Null while it isn't
   * showing a definition at all; `unchecked` where no verdict stands, whether an older server
   * sent none or the dated check couldn't be read. Neither is a quieter way of saying it holds.
   */
  type GroundingState =
    | { kind: "ready"; grounding: GlossaryGrounding }
    | { kind: "loading" }
    | { kind: "unchecked"; note: string }
    | null;

  const groundingOf = (value: unknown): GroundingState => {
    const grounding = glossaryGroundingOf(value);
    return grounding
      ? { kind: "ready", grounding }
      : { kind: "unchecked", note: "Dependencies weren't checked — this server doesn't say whether they hold." };
  };

  /** One checked dependency, opening in place where a definition or a source stands behind it. */
  function dependencyRow(dependency: GlossaryDependency): HTMLElement {
    const row = document.createElement("li");
    row.className = "glossary-dependency";
    row.setAttribute("data-status", dependency.status);
    row.setAttribute("data-depth", String(dependency.depth));
    // A term two steps away stands in from the one that leans on it; the indent stops where it
    // would start eating the words on a phone.
    row.style.marginLeft = `${Math.min(dependency.depth - 1, 3) * 0.8}rem`;
    const head = document.createElement("div");
    head.className = "glossary-dependency-head";
    const chip = document.createElement("span");
    chip.className = "glossary-dependency-chip";
    chip.setAttribute("data-status", dependency.status);
    chip.textContent = dependency.status === "grounded" ? "Grounded"
      : dependency.status === "unattempted" ? "Unattempted" : "Dangling";
    head.append(chip);
    const detail = document.createElement("div");
    detail.className = "glossary-dependency-detail";
    detail.hidden = true;
    if (dependency.definition) {
      const words = document.createElement("p");
      words.className = "glossary-dependency-definition";
      words.textContent = dependency.definition;
      detail.append(words);
    }
    if (dependency.source) {
      const line = document.createElement("p");
      line.className = "glossary-dependency-source";
      line.append(document.createTextNode("Source: "));
      const label = String(dependency.source.label ?? "").trim() || "source";
      // The same check the definition's own source gets: an in-app message, a document key or an
      // `https` site, and anything else as plain words. A message jumps in the app, since a
      // source the cache dropped may still open upstream.
      const target = glossarySourceTarget(dependency.source);
      if (target?.kind === "document") {
        const button = document.createElement("button");
        button.type = "button";
        button.className = "glossary-entry-link";
        button.textContent = label;
        button.setAttribute("data-glossary-doc", target.key);
        button.addEventListener("click", (event) => {
          event?.preventDefault?.(); event?.stopPropagation?.(); closePopover(); deps.openDocument(target.key);
        });
        line.append(button);
      } else if (target) {
        const link = document.createElement("a");
        link.className = "glossary-entry-link";
        link.textContent = label;
        link.setAttribute("href", target.href);
        if (target.kind === "link") {
          link.setAttribute("target", "_blank");
          link.setAttribute("rel", "noopener noreferrer");
        } else {
          link.addEventListener("click", (event) => {
            if (event.ctrlKey || event.metaKey || event.shiftKey || event.altKey || (event.button || 0) > 0) return;
            event?.preventDefault?.(); event?.stopPropagation?.(); closePopover(); deps.jumpToMessage(target.ref);
          });
        }
        line.append(link);
      } else {
        const plain = document.createElement("span");
        plain.textContent = label;
        line.append(plain);
      }
      detail.append(line);
    }
    if (dependency.definition || dependency.source) {
      const button = document.createElement("button");
      button.type = "button";
      button.className = "glossary-dependency-open";
      button.textContent = dependency.term;
      button.setAttribute("aria-expanded", "false");
      button.addEventListener("click", (event) => {
        event?.preventDefault?.();
        event?.stopPropagation?.();
        detail.hidden = !detail.hidden;
        button.setAttribute("aria-expanded", String(!detail.hidden));
        placePopover();
      });
      head.append(button);
    } else {
      const term = document.createElement("span");
      term.className = "glossary-dependency-term";
      term.textContent = dependency.term;
      head.append(term);
    }
    const origin = dependency.origin ? glossaryOriginLabel(dependency.origin) : "";
    const note = document.createElement("span");
    note.className = "glossary-dependency-note";
    note.textContent = origin
      ? `${origin} · ${glossaryDependencyNote(dependency)}`
      : glossaryDependencyNote(dependency);
    head.append(note);
    row.append(head, detail);
    return row;
  }

  /** Draw the verdict under the definition, or take the whole section away where none stands. */
  function renderGrounding(state: GroundingState): void {
    const box = deps.byId("glossary-popover-grounding");
    const list = deps.byId("glossary-popover-dependencies");
    const more = deps.byId("glossary-popover-grounding-more");
    list.replaceChildren();
    more.textContent = "";
    setHiddenIfChanged(more, true);
    if (!state) {
      deps.byId("glossary-popover-grounding-state").textContent = "";
      box.removeAttribute("data-grounding");
      setHiddenIfChanged(box, true);
      return;
    }
    const line = deps.byId("glossary-popover-grounding-state");
    if (state.kind !== "ready") {
      line.textContent = state.kind === "loading" ? "Checking its dependencies…" : state.note;
      box.setAttribute("data-grounding", state.kind);
      setHiddenIfChanged(box, false);
      return;
    }
    const { grounding } = state;
    line.textContent = glossaryGroundingNote(grounding);
    box.setAttribute("data-grounding", grounding.status);
    list.replaceChildren(...grounding.dependencies.map(dependencyRow));
    if (grounding.unattempted > 0) {
      const chip = document.createElement("span");
      chip.className = "glossary-dependency-chip";
      chip.setAttribute("data-status", "unattempted");
      chip.textContent = "Unattempted";
      more.replaceChildren(chip, document.createTextNode(grounding.unattempted === 1
        ? " 1 more dependency wasn't checked in this request."
        : ` ${grounding.unattempted} more dependencies weren't checked in this request.`));
      setHiddenIfChanged(more, false);
    }
    setHiddenIfChanged(box, false);
  }

  function showPopover(
    term: string,
    body: string,
    source: GlossaryTerm["source"],
    savedNote: boolean,
    known = false,
    note = "",
    grounding: GroundingState = null,
  ): number {
    popoverToken += 1;
    popoverTerm = known ? term : null;
    setHiddenIfChanged(deps.byId("glossary-popover-hide"), !known || hiddenNorms().has(normalize(term)));
    setHiddenIfChanged(deps.byId("glossary-popover-delete"), !(known && byNorm.get(normalize(term))?.origin === "dynamic"));
    if (known) { setHiddenIfChanged(deps.byId("glossary-candidate-row"), true); setHiddenIfChanged(deps.byId("glossary-popover-ask"), true); }
    deps.byId("glossary-popover-state").textContent = note;
    deps.byId("glossary-popover-term").textContent = term;
    deps.byId("glossary-popover-body").textContent = savedNote
      ? `${body} Saved to the glossary.`
      : body;
    const sourceLine = deps.byId("glossary-popover-source");
    const link = deps.byId("glossary-popover-link");
    // `#2233`. A source links only where it is checked to be an in-app message address, a document
    // key or an `https` site (`glossarySourceTarget`); anything else shows no line.
    const target = glossarySourceTarget(source);
    popoverSource = source && target && target.kind === "message" ? target.ref : null;
    if (source && target) {
      link.textContent = String(source.label ?? "") || "source";
      link.removeAttribute("target");
      link.removeAttribute("rel");
      if (target.kind === "document") {
        link.setAttribute("href", "#");
        link.setAttribute("data-glossary-doc", target.key);
        link.removeAttribute("data-msg");
      } else {
        link.setAttribute("href", target.href);
        link.removeAttribute("data-glossary-doc");
        if (target.kind === "link") {
          link.setAttribute("target", "_blank");
          link.setAttribute("rel", "noopener noreferrer");
        }
      }
      setHiddenIfChanged(sourceLine, false);
    } else {
      setHiddenIfChanged(sourceLine, true);
    }
    renderGrounding(grounding);
    setHiddenIfChanged(popover(), false);
    placePopover();
    return popoverToken;
  }


  /**
   * When the message a tapped term stands in was written (`#3456`). A grouped row draws one
   * `.md` box per message in order and holds the messages on the element, so the box the tap
   * stands in names the exact message rather than the row's first; a row drawn another way falls
   * back to its first message, then to the time it shows. Null where nothing dates it, and the
   * standing meaning is offered without a date.
   */
  function tappedMessageAt(button: Element): number | null {
    let box: Element | null = null;
    let row: Element | null = null;
    for (let at: Node | null = button; at; at = at.parentNode) {
      if (at.nodeType !== 1) continue;
      const element = at as Element;
      if (!box && element.classList?.contains("md")) box = element;
      if (element.tagName.toUpperCase() === "LI") { row = element; break; }
    }
    if (!row) return null;
    const messages = rowMessages(row);
    let message = messages[0];
    if (box?.parentNode) {
      const boxes = Array.from((box.parentNode as Element).children ?? [])
        .filter((one) => one.classList?.contains("md"));
      const at = boxes.indexOf(box);
      if (at >= 0 && messages[at]) message = messages[at];
    }
    const sent = Date.parse(String(message?.timestamp ?? ""));
    if (Number.isFinite(sent)) return sent;
    const shown = typeof row.querySelector === "function" ? row.querySelector("time.msg-time") : null;
    const dated = Date.parse(String(shown?.getAttribute?.("datetime") ?? ""));
    return Number.isFinite(dated) ? dated : null;
  }

  function closePopover(): void {
    // `#2231 vibe-talk-selection-strip-atomic`. Only the popover closes: WTF? stays with the strip it
    // belongs to (shown and hidden only by the quoting view, with Quoted reply and the X, `#2195`).
    setHiddenIfChanged(popover(), true);
  }

  function selectionInfo(
    given?: Range,
  ): { text: string; messageId: string; context: string } | null {
    const sel = typeof getSelection === "function" ? getSelection() : null;
    if (!given && (!sel || sel.isCollapsed || !sel.rangeCount)) return null;
    const range = given ?? (sel as Selection).getRangeAt(0);
    const text = range.toString().split(/\s+/).filter(Boolean).join(" ").trim();
    if (!text) return null;
    let node: Node | null = range.startContainer;
    let row: Element | null = null;
    while (node) {
      if (node.nodeType === 1) {
        const element = node as Element;
        if (element.tagName === "LI" || element.getAttribute("role") === "row") {
          row = element;
          break;
        }
      }
      node = node.parentNode;
    }
    const ids = row ? deps.idsOf(row) : [];
    const rect = range.getBoundingClientRect();
    anchor = { top: rect.top, left: rect.left, bottom: rect.bottom };
    return {
      text,
      messageId: ids.length ? String(ids[0]) : "",
      context: row ? (row.textContent || "").split(/\s+/).join(" ").slice(0, 500) : text,
    };
  }

  // The last live selection's range, kept (unread) because a phone tap on
  // the button can clear the browser selection before the press reads it
  // (the same hold Quote reply keeps). Its words are read once, at press.
  let lastRange: Range | null = null;
  /**
   * `#2429 vibe-talk-typing-never-lags`. The roots a pass left unlinked because a selection stood:
   * linked when that selection collapses, and nothing else is. The caret in a composer is a collapsed
   * selection too, moved by every keystroke; relinking the whole list at each one scanned every row's
   * text against every term, about 90 ms a key on a long channel.
   */
  const skippedForSelection = new Set<ParentNode>();

  let pendingInfo: { text: string; messageId: string; context: string; channel: string } | null = null;
  async function pressWtf(): Promise<void> {
    const info = selectionInfo() ?? (lastRange ? selectionInfo(lastRange) : null);
    const channel = deps.selectedChannelId();
    if (!info || !channel) return;
    const stands = capture();
    if (!stands()) return;
    const mine = generation;
    pendingInfo = { ...info, channel };
    popoverOpener = wtf();
    anchor = anchor ?? { top: 80, left: 16, bottom: 120 };
    showPopover(info.text, "Narrowing the term…", null, false);
    let term = info.text;
    try {
      const answer = (await deps.api(`/api/v1/channels/${encodeURIComponent(channel)}/glossary/candidate`, { method: "POST", body: { selected: info.text, context: info.context } })) as { term?: string };
      if (answer?.term) term = answer.term;
    } catch { /* editable local candidate */ }
    // Forgotten while the candidate was on the wire (`#3469` review): the
    // local fallback would put the selected words straight back into the
    // popover the forget had just blanked.
    if ((mine !== generation || !stands())) return;
    showPopover(term, "Define this term?", null, false);
    deps.byId("glossary-candidate").value = term;
    setHiddenIfChanged(deps.byId("glossary-candidate-row"), false);
    setHiddenIfChanged(deps.byId("glossary-popover-ask"), true);
  }
  async function defineCandidate(): Promise<void> {
    const info = pendingInfo; if (!info) return;
    const stands = capture();
    if (!stands()) return;
    const mine = generation;
    const term = deps.byId("glossary-candidate").value.trim() || info.text;
    setHiddenIfChanged(deps.byId("glossary-candidate-row"), true);
    showPopover(term, "Looking this up…", null, false);
    try {
      const answer = (await deps.api(`/api/v1/channels/${encodeURIComponent(info.channel)}/glossary/lookup`, { method: "POST", body: { selected: term, message_id: info.messageId || null, context: info.context } })) as { state?: string; term?: string; definition?: string | null; source?: GlossaryTerm["source"]; reason?: string | null; saved?: boolean; grounding?: unknown };
      if ((mine !== generation || !stands())) return;
      if (answer?.state === "found" && answer.definition) {
        showPopover(String(answer.term || term), String(answer.definition), answer.source ?? null,
          answer.saved === true, true, "", groundingOf(answer.grounding));
        await refreshTerms();
        if ((mine !== generation || !stands())) return;
        const log = document.getElementById("discord-log"); if (log) linkTermsIn(log, true);
      } else if (answer?.state === "unattempted") {
        // `#3462`: the budget ran out before this term, which says nothing about whether a
        // definition stands. A miss would be a claim nobody checked.
        showPopover(term, `“${term}” wasn't checked just now — the lookup's budget ran out first.`, null, false);
        setHiddenIfChanged(deps.byId("glossary-popover-ask"), false);
      } else {
        showPopover(term, `Couldn't define “${term}” from history.${answer?.reason ? ` ${answer.reason}` : ""}`, null, false);
        setHiddenIfChanged(deps.byId("glossary-popover-ask"), false);
      }
    } catch {
      if ((mine !== generation || !stands())) return;
      showPopover(term, `Couldn't define “${term}” from history.`, null, false);
      setHiddenIfChanged(deps.byId("glossary-popover-ask"), false);
    }
  }
  async function askAgent(): Promise<void> {
    const info = pendingInfo; if (!info) return;
    const stands = capture();
    if (!stands()) return;
    const mine = generation;
    const term = deps.byId("glossary-popover-term").textContent || info.text;
    setHiddenIfChanged(deps.byId("glossary-popover-ask"), true);
    showPopover(term, "Asking the coding agent…", null, false);
    try {
      const asked = Date.now();
      const posted = (await deps.api(`/api/v1/channels/${encodeURIComponent(info.channel)}/reply`, { method: "POST", body: { text: `What does “${term}” mean here? Please define it in one sentence.`, reply_to: info.messageId || null } })) as { posted?: { id?: string } };
      if ((mine !== generation || !stands())) return;
      const questionId = posted?.posted?.id || null;
      showPopover(term, "Asked the coding agent. Watching for its reply…", null, false);
      const check = async (left: number): Promise<void> => {
        // The timer holds no handle to cancel (`#3469` review), so the check
        // itself stands down: before the ask, which would otherwise go out
        // fresh every fifteen seconds for ten minutes, and again behind it.
        if ((mine !== generation || !stands())) return;
        let answer: { state?: string; definition?: string; source?: GlossaryTerm["source"]; grounding?: unknown };
        try {
          answer = (await deps.api(`/api/v1/channels/${encodeURIComponent(info.channel)}/glossary/extract`, { method: "POST", body: { selected: term, term, question_id: questionId, asked_ms: asked } })) as { state?: string; definition?: string; source?: GlossaryTerm["source"]; grounding?: unknown };
        } catch (error) {
          if ((mine !== generation || !stands())) return;
          throw error;
        }
        if ((mine !== generation || !stands())) return;
        if (answer?.state === "found" && answer.definition) {
          showPopover(term, answer.definition, answer.source ?? null, true, true, "", groundingOf(answer.grounding));
          await refreshTerms();
        }
        else if (left > 0) setTimeout(() => void check(left - 1), 15000);
        else showPopover(term, `“${term}” is unresolved: no defining reply yet.`, null, false);
      };
      await check(40);
    } catch {
      if ((mine !== generation || !stands())) return;
      showPopover(term, "Couldn't ask the coding agent.", null, false); setHiddenIfChanged(deps.byId("glossary-popover-ask"), false);
    }
  }

  /**
   * How a linked term stands (`#3462`). The underline follows the standing verdict, because the
   * linker doesn't know which message a text node will be read in; the popover asks for that
   * instant and can say better. An older server sends no verdict, and its links keep the plain
   * underline they always had rather than being marked on a guess.
   */
  function dressTermButton(button: HTMLElement, entry: GlossaryTerm): void {
    const grounding = glossaryGroundingOf(entry.grounding);
    button.className = grounding && grounding.status !== "grounded"
      ? "glossary-term glossary-term-ungrounded" : "glossary-term";
    if (grounding) button.setAttribute("data-grounding", grounding.status);
    else button.removeAttribute("data-grounding");
  }

  function linkTermsIn(root: ParentNode, force = false): void {
    if (!terms.length || termsChannel !== deps.selectedChannelId()) return;
    // A document with no tree walker (a test's DOM) links nothing; every browser has one.
    if (typeof document.createTreeWalker !== "function" || typeof NodeFilter === "undefined") return;
    // While any selection stands, linking anywhere risks the list rebuild
    // it triggers collapsing that selection; the press re-links on landing.
    if (!force) {
      const liveSel = typeof getSelection === "function" ? getSelection() : null;
      if (liveSel && !liveSel.isCollapsed) {
        // `#2429`: linked once the selection lets go (the selectionchange below), and only then.
        skippedForSelection.add(root);
        return;
      }
    }
    // Never rewrite the row the reader is selecting in: replacing its text
    // nodes would collapse the selection the WTF? press stands on. `force`
    // is the press having landed: the popover stands on its own now.
    let selectedRow: Element | null = null;
    const live = typeof getSelection === "function" ? getSelection() : null;
    if (!force && live && !live.isCollapsed && live.rangeCount) {
      let at: Node | null = live.getRangeAt(0).startContainer;
      while (at) {
        if (at.nodeType === 1 && (at as Element).tagName === "LI") {
          selectedRow = at as Element;
          break;
        }
        at = at.parentNode;
      }
    }
    const walker = document.createTreeWalker(root as Node, NodeFilter.SHOW_TEXT, {
      acceptNode(node) {
        if (!node.textContent || !node.textContent.trim()) return NodeFilter.FILTER_REJECT;
        if (selectedRow && selectedRow.contains(node)) return NodeFilter.FILTER_REJECT;
        let at: Node | null = node.parentNode;
        while (at && at !== root) {
          if (at.nodeType === 1) {
            const element = at as Element;
            const tag = element.tagName;
            if (tag === "A" || tag === "CODE" || tag === "PRE" || tag === "BUTTON") {
              return NodeFilter.FILTER_REJECT;
            }
            if (element.classList.contains("glossary-term")) return NodeFilter.FILTER_REJECT;
          }
          at = at.parentNode;
        }
        return NodeFilter.FILTER_ACCEPT;
      },
    });
    const nodes: Text[] = [];
    for (let node = walker.nextNode(); node; node = walker.nextNode()) nodes.push(node as Text);
    const hidden = hiddenNorms();
    for (const node of nodes) {
      const text = node.textContent || "";
      const lower = text.toLowerCase();
      let best: { at: number; entry: GlossaryTerm } | null = null;
      for (const entry of terms) {
        if (hidden.has(normalize(entry.term))) continue;
        const at = glossaryMatchAt(text, entry, lower);
        if (at >= 0 && (!best || at < best.at || (at === best.at && entry.term.length > best.entry.term.length))) {
          best = { at, entry };
        }
      }
      if (!best) continue;
      const { at, entry } = best;
      const before = text.slice(0, at);
      const matched = text.slice(at, at + entry.term.length);
      const after = text.slice(at + entry.term.length);
      const button = document.createElement("button");
      button.type = "button";
      dressTermButton(button, entry);
      button.textContent = matched;
      button.setAttribute("data-glossary-term", entry.term);
      const parent = node.parentNode;
      if (!parent) continue;
      if (after) parent.insertBefore(document.createTextNode(after), node.nextSibling);
      parent.insertBefore(button, node.nextSibling);
      node.textContent = before;
      // One link per text node per pass; later passes catch the rest.
      void linkTermsIn(parent as unknown as ParentNode);
    }
  }

  /** Read the known terms and link them in the lists; rejects when they could not be read. */
  async function fetchTerms(): Promise<GlossaryTerm[]> {
    const stands = capture();
    if (!stands()) return [];
    const mine = generation;
    const channel = deps.selectedChannelId();
    const answer = (await deps.api(`/api/v1/glossary/terms?channel=${encodeURIComponent(channel)}`, { method: "GET" })) as {
      terms?: GlossaryTerm[];
    };
    // Another channel's terms, or another credential's, link nothing here.
    if ((mine !== generation || !stands()) || channel !== deps.selectedChannelId()) return [];
    const list = answer && Array.isArray(answer.terms) ? answer.terms : [];
    for (const id of ["discord-log", "pinned-log"]) {
      const root = document.getElementById(id);
      if (!root) continue;
      for (const button of Array.from(root.querySelectorAll(".glossary-term"))) {
        const held = normalize(button.getAttribute("data-glossary-term") || button.textContent || "");
        const entry = list.find((one) => normalize(one.term) === held);
        if (termsChannel !== channel || !entry) {
          button.replaceWith(document.createTextNode(button.textContent || ""));
        } else {
          // `#3462`: a kept button takes the new verdict where it stands. The linker never
          // revisits a term it already drew, so a source that moved since the last read would
          // otherwise keep the plain underline until the row happened to redraw.
          dressTermButton(button as HTMLElement, entry);
        }
      }
    }
    termsChannel = channel;
    terms = [...list].sort((a, b) => b.term.length - a.term.length);
    byNorm = new Map(terms.map((entry) => [normalize(entry.term), entry]));
    const log = document.getElementById("discord-log");
    if (log) linkTermsIn(log);
    const pinned = document.getElementById("pinned-log");
    if (pinned) linkTermsIn(pinned);
    return list;
  }

  async function refreshTerms(): Promise<void> {
    try {
      await fetchTerms();
    } catch {
      // No term list: nothing links, the WTF? press still answers for itself.
    }
  }

  /**
   * The dated check behind a tapped term (`#3462`). The definition is already on screen from the
   * term list, so this only fills the verdict in — for the tapped message's instant, since which
   * meaning of a dependency stood changes inside an interval and the list's standing verdict
   * could be true of today and false of the message being read. A check that couldn't be read
   * says so where it stands; it never falls back to the standing verdict, which would be an
   * answer about a different date wearing this one's clothes.
   */
  async function loadGrounding(term: string, at: number, token: number, channel: string): Promise<void> {
    const stands = capture();
    if (!stands()) return;
    const mine = generation;
    let state: GroundingState;
    try {
      const answer = (await deps.api(
        `/api/v1/channels/${encodeURIComponent(channel)}/glossary/grounding`
        + `?term=${encodeURIComponent(term)}&at_ms=${encodeURIComponent(String(at))}`,
        { method: "GET" },
      )) as { grounding?: unknown };
      const grounding = glossaryGroundingOf(answer?.grounding);
      state = grounding
        ? { kind: "ready", grounding }
        : { kind: "unchecked", note: "Dependencies weren't checked for this message." };
    } catch {
      state = { kind: "unchecked", note: "Dependencies weren't checked for this message." };
    }
    // Another credential, another channel or another popover owns the screen now.
    if ((mine !== generation || !stands()) || token !== popoverToken || channel !== deps.selectedChannelId()) return;
    if (popover().hidden) return;
    renderGrounding(state);
    placePopover();
  }


  /**
   * This channel's recent Daily runs (`#3457`), read fresh at every panel open. The channel and
   * the credential are both captured first, as the term list captures them, because unknown words
   * from another channel would be worse than none at all.
   */
  async function fetchUnderstanding(): Promise<GlossaryUnderstanding | null> {
    const stands = capture();
    if (!stands()) return null;
    const mine = generation;
    const channel = deps.selectedChannelId();
    if (!channel) return null;
    const answer = await deps.api(
      `/api/v1/channels/${encodeURIComponent(channel)}/glossary/understanding?days=7`,
      { method: "GET" },
    );
    if ((mine !== generation || !stands()) || channel !== deps.selectedChannelId()) return null;
    return glossaryUnderstandingOf(answer);
  }

  // `#2233 vibe-talk-glossary-popup`. The full-screen glossary; it reads the same term list, fresh at
  // every open, and links the lists with it as a lookup does.
  const panel = createGlossaryPanel({
    byId: deps.byId,
    loadTerms: () => fetchTerms(),
    loadUnderstanding: () => fetchUnderstanding(),
    openDocument: (key) => deps.openDocument(key),
    jumpToMessage: (ref) => deps.jumpToMessage(ref),
    scheduleBackSync: () => deps.scheduleBackSync?.(),
    hiddenNorms,
    unhide: unhideTerm,
    captureCredential: deps.captureCredential,
  });

  // Terms load lazily on first selection, never at page load: a page that
  // only reads must not spend a glossary read (or any read with its token).
  let termsAskedFor = "";
  function ensureTerms(): void {
    if (termsAskedFor === deps.selectedChannelId() || !deps.tokenKnown() || !deps.glossaryAvailable()) return;
    termsAskedFor = deps.selectedChannelId();
    void refreshTerms();
  }

  listen<Event>(document, "selectionchange", () => {
    ensureTerms();
    // Keep the range unread: a drag must not read the words at every move
    // (Quote reply reads them once, at press; so does this).
    const sel = typeof getSelection === "function" ? getSelection() : null;
    if (sel && !sel.isCollapsed && sel.rangeCount) {
      try {
        lastRange = sel.getRangeAt(0).cloneRange();
      } catch {
        lastRange = null;
      }
    }
    // A collapsed selection frees what a pass left unlinked while it stood (`#2429`: that, and
    // nothing else; a caret moving in a box finds nothing left and costs nothing).
    if (sel && sel.isCollapsed && terms.length && skippedForSelection.size) {
      const roots = [...skippedForSelection];
      skippedForSelection.clear();
      for (const root of roots) if ((root as Node).isConnected) linkTermsIn(root);
    }
    // `#2231 vibe-talk-selection-strip-atomic`. WTF?'s visibility is not decided here: the quoting
    // view shows the whole strip, WTF? included, in one call at its next frame.
  });
  listen<MouseEvent>(wtf(), "click", (event) => {
    event.preventDefault();
    event.stopPropagation();
    void pressWtf();
  });
  listen<MouseEvent>(deps.byId("glossary-popover-hide"), "click", () => {
    const term = popoverTerm;
    if (!term) return;
    if (hiddenNorms().has(normalize(term)) || writeHidden([...hiddenList, term])) closePopover();
    else deps.byId("glossary-popover-state").textContent =
      `Couldn't hide “${term}”: the hidden list is too large for the server to keep. Nothing was removed.`;
  });
  listen<MouseEvent>(deps.byId("glossary-popover-define"), "click", () => void defineCandidate());
  listen<MouseEvent>(deps.byId("glossary-popover-ask"), "click", () => void askAgent());
  listen<MouseEvent>(deps.byId("glossary-popover-delete"), "click", () => {
    const term = popoverTerm; const channel = deps.selectedChannelId(); if (!term || !channel) return;
    const stands = capture();
    if (!stands()) return;
    const mine = generation;
    void deps.api(`/api/v1/channels/${encodeURIComponent(channel)}/glossary/delete`, { method: "POST", body: { selected: term, term } }).then(async () => {
      // The refresh behind a delete is a fresh read (`#3469` review): a
      // forgotten credential's delete doesn't earn the next token one.
      if ((mine !== generation || !stands())) return;
      closePopover(); await refreshTerms();
    }, () => {
      // The store can refuse a deletion (`#3456`: a store it can't normalize refuses
      // every append), and the reader is owed that in the popover, with the term still
      // standing, rather than a throw nobody sees.
      if (mine === generation && stands()) {
        deps.byId("glossary-popover-state").textContent =
          `Couldn't delete “${term}”: the glossary store didn't finish the deletion, so the term is still there.`;
      }
    });
  });
  listen<MouseEvent>(deps.byId("glossary-popover-close"), "click", () => closePopover());
  // `#2233`. The Glossary button: the popover gives way to the full-screen glossary, at the term the
  // popover showed when it showed one, and the focus goes back to what opened the popover on close.
  listen<MouseEvent>(deps.byId("glossary-popover-open"), "click", (event) => {
    event?.preventDefault?.();
    event?.stopPropagation?.();
    const term = popoverTerm;
    const opener = popoverOpener;
    closePopover();
    panel.open({ term, returnFocus: opener });
  });
  listen<MouseEvent>(deps.byId("glossary-popover-link"), "click", (event) => {
    const key = (event.currentTarget as HTMLElement).getAttribute("data-glossary-doc");
    if (key) {
      event.preventDefault();
      closePopover();
      deps.openDocument(key);
      return;
    }
    // `#2273 vibe-talk-cross-view-back-lands-wrong`: a message source is the app's own link
    // jump, as the glossary panel's is, with the reader's spot and a Back level; followed
    // as an address it reloaded the page on that message instead. A modified click (a new
    // tab) is still the browser's.
    const ref = popoverSource;
    if (ref && !(event.ctrlKey || event.metaKey || event.shiftKey || event.altKey || (event.button || 0) > 0)) {
      event.preventDefault();
      closePopover();
      deps.jumpToMessage(ref);
    }
  });
  listen<KeyboardEvent>(document, "keydown", (event) => {
    if (event.key === "Escape") closePopover();
  });
  listen<MouseEvent>(document, "click", (event) => {
    const target = event.target as Element | null;
    const termButton =
      target && typeof target.closest === "function" ? target.closest(".glossary-term") : null;
    if (termButton) {
      const held = termButton as HTMLElement;
      const entry = termsChannel === deps.selectedChannelId() ? byNorm.get(normalize(held.getAttribute("data-glossary-term") || held.textContent || "")) : undefined;
      if (entry) {
        const rect = termButton.getBoundingClientRect();
        anchor = { top: rect.top, left: rect.left, bottom: rect.bottom };
        popoverOpener = held;
        const at = tappedMessageAt(held);
        const dated = glossaryMeaningAt(entry, at);
        // `#3462`: a dated message gets a dated check behind the definition. An older server
        // sent no standing verdict either, so there's no route to ask and the popover says the
        // dependencies weren't checked instead of spending a request on a 404. A message
        // nothing dates reads the standing verdict the list already carried.
        const standing = glossaryGroundingOf(entry.grounding);
        const token = showPopover(
          entry.term,
          dated?.meaning.definition ?? entry.definition,
          dated ? dated.meaning.source : entry.source,
          false,
          true,
          glossaryMeaningNote(entry, at),
          at !== null && standing ? { kind: "loading" } : groundingOf(entry.grounding),
        );
        if (at !== null && standing) void loadGrounding(entry.term, at, token, termsChannel);
      }
      return;
    }
    if (!popover().hidden && target && !popover().contains(target) && target !== wtf()) {
      closePopover();
    }
  });

  const log = document.getElementById("discord-log");
  let scheduled = false;
  // `#2429`: the rows a change touched, linked at the next frame; never the whole list. A row drawn
  // or a message's words redrawn is linked, as before. A change inside the reply box (the line under
  // it, the draft's state, the box's own words) links nothing, nor does one that touches no words.
  const changedRows = new Set<Element>();
  const rowOf = (node: Node | null): Element | null => {
    let at: Node | null = node;
    while (at && at.parentNode && at.parentNode !== log) at = at.parentNode;
    return at && at.parentNode === log && at.nodeType === 1 ? at as Element : null;
  };
  const inComposer = (node: Node | null): boolean => {
    const element = node && (node.nodeType === 1 ? node as Element : node.parentElement);
    return Boolean(element && typeof element.closest === "function"
      && element.closest("#column-reply, #side-reply, textarea, input, [contenteditable]"));
  };
  const touchesBody = (record: MutationRecord): boolean => {
    const target = record.target.nodeType === 1 ? record.target as Element : record.target.parentElement;
    if (target && typeof target.closest === "function" && target.closest(".body")) return true;
    for (const added of record.addedNodes) {
      if (added.nodeType !== 1) continue;
      const element = added as Element;
      if (element.classList.contains("body") || (typeof element.querySelector === "function" && element.querySelector(".body"))) return true;
    }
    return false;
  };
  const linkChanged = (): void => {
    scheduled = false;
    const rows = [...changedRows];
    changedRows.clear();
    for (const row of rows) if (row.isConnected) linkTermsIn(row);
  };
  const observer =
    typeof MutationObserver === "function" && log
      ? new MutationObserver((records) => {
          if (!terms.length) return;
          for (const record of records) {
            if (inComposer(record.target)) continue;
            if (record.target === log) {
              for (const added of record.addedNodes) if (added.nodeType === 1 && !inComposer(added)) changedRows.add(added as Element);
              continue;
            }
            // Only a change to a message's words can need a link: a row's time ticking over, its
            // chips and controls redrawn, its read state, touch no `.body` and link nothing.
            if (!touchesBody(record)) continue;
            const row = rowOf(record.target);
            if (row && !inComposer(row)) changedRows.add(row);
          }
          if (!changedRows.size || scheduled) return;
          scheduled = true;
          if (typeof requestAnimationFrame === "function") requestAnimationFrame(linkChanged);
          else linkChanged();
        })
      : null;
  if (observer && log) observer.observe(log, { childList: true, subtree: true });

  function forget(): void {
    generation += 1;
    panel.forget();
    terms = [];
    byNorm = new Map();
    termsChannel = "";
    termsAskedFor = "";
    pendingInfo = null;
    lastRange = null;
    anchor = null;
    popoverTerm = null;
    popoverOpener = null;
    popoverSource = null;
    skippedForSelection.clear();
    changedRows.clear();
    // The links come off whichever lists still stand, since each button names
    // its term in an attribute the row's own clearing may not have reached
    // yet; the words under one are the row's, and the row's owner takes them.
    for (const id of ["discord-log", "pinned-log"]) {
      const root = document.getElementById(id);
      if (!root) continue;
      for (const button of Array.from(root.querySelectorAll(".glossary-term"))) {
        button.replaceWith(document.createTextNode(button.textContent || ""));
      }
    }
    // Blanked, not only hidden (`#3469` review): `closePopover` keeps the term,
    // its definition, the candidate and the source's address where the next
    // open, or anyone inspecting the page, would still find them.
    deps.byId("glossary-popover-state").textContent = "";
    deps.byId("glossary-popover-term").textContent = "";
    deps.byId("glossary-popover-body").textContent = "";
    // `#3462`: the dependencies go with the definition, rows and all, and a dated check still
    // on the wire finds its token moved when it lands.
    popoverToken += 1;
    renderGrounding(null);
    deps.byId("glossary-candidate").value = "";
    const link = deps.byId("glossary-popover-link");
    link.textContent = "";
    for (const name of ["href", "target", "rel", "data-glossary-doc", "data-msg"]) link.removeAttribute(name);
    for (const id of ["glossary-popover-source", "glossary-candidate-row", "glossary-popover-ask",
      "glossary-popover-hide", "glossary-popover-delete"] as const) {
      setHiddenIfChanged(deps.byId(id), true);
    }
    closePopover();
  }

  hiddenList = readHidden();
  renderHiddenSettings();
  return {
    refreshTerms,
    applyHiddenTerms() { hiddenList = readHidden(); applyHiddenToLists(); },
    panelOpen: () => panel.isOpen(),
    closePanel: () => panel.close(),
    forget,
    unmount() {
      observer?.disconnect();
      panel.unmount();
      unmount();
    },
  };
}
