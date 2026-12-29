// The search and the filter chips' listeners (`#129 message-search`, `#206 pin-message`, `#211 link-filter`, `#212
// link-filter`, `#251 author-filter`, `#266 link-filter-kinds`, `#620 link-url-chip`, `#249 search-highlight`,
// `#262 search-load-older`; `#624 voice-page-modularity`, moved from the legacy script's wiring into view/channel for
// the plan's step 17): the glass and the filters as toggles, each kind of link, the search field's typing, Enter and
// Escape. What each does is the page's; mounted once, in the page's order, and taken down again.

import { createListening } from "../dom/index.ts";
import { LINK_KINDS } from "../../present/rows/index.ts";

/** A keydown in the search field, as far as its listener reads it. */
export interface SearchKey {
  readonly key?: string;
  readonly isComposing?: boolean;
  preventDefault?(): void;
}

export interface FilterChipsDependencies {
  /** Bring an element into view through the scroll owner (`#1251 scroll-single-owner`). */
  intoView(element: Element, block: string, inline?: string): void;
  /** An element of the page by id, in the column the code is working in. */
  byId(id: string): HTMLElement;
  /** Whether the search is open, and opening or closing it (closing clears it). */
  searchOpen(): boolean;
  setSearchOpen(open: boolean): void;
  /** Whether only the messages with links are shown, and showing only them or all again. */
  linksOnly(): boolean;
  setLinksOnly(on: boolean): void;
  /** `#3506`: whether Unread only stands, and turning it on or off. Optional for doubles. */
  unreadOnly?(): boolean;
  setUnreadOnly?(on: boolean): void;
  /** Everyone, Mine, Theirs, in turn. */
  cycleAuthorFilter(): void;
  /** Whether a kind of link is hidden, and showing or hiding it. */
  linkKindHidden(kind: string): boolean;
  setLinkKindShown(kind: string, shown: boolean): void;
  /** Whether links are shown as their addresses, and showing them so or by name. */
  linksRaw(): boolean;
  setLinksRaw(raw: boolean): void;
  linksMenuOpen?(): boolean;
  setLinksMenuOpen?(open: boolean): void;
  setLinksUrlsOnly?(on: boolean): void;
  setLinksIncludeText?(on: boolean): void;
  /** Run `change`, the reader's message kept where it is on the screen (`#243 filter-keeps-selection`). */
  keepingFilterPlace(change: () => void): void;
  /** Run `change`, Hide read stepping aside or coming back as the search's terms come and go (`#262`). */
  liftingHideRead(change: () => void): void;
  /** The search's words: set from the field, read, and the words whose hits are marked. */
  setQuery(text: string): void;
  query(): string;
  setMarked(text: string): void;
  /** Whether `text` has a word to find. */
  searchTyped(text: string): boolean;
  /** Draw every column's chips again. */
  renderEveryColumnsTools(): void;
  /**
   * `#1913`: the typing-fast pass (row visibility from cached folded text), run inside the input
   * event. Absent: the full change below runs at once, as before.
   */
  applySearchFast?(): void;
  /**
   * `#1913`: run the full filter change once the typing pauses (debounced by the page; each call
   * replaces the pending one). Absent: the full change runs at once, as before.
   */
  deferFullSearch?(fn: () => void): void;
  /** `#3217`: run the pending settled pass now (Enter). */
  flushFullSearch?(): void;
  /** Whether the right column is drawn, and filtering its cards again. */
  sideColumnUp(): boolean;
  refilterSideCards(): void;
  /** Mark the hits once the typing pauses, or now. */
  markSearchSoon(): void;
  markSearchNow(): void;
  /** A search ran with `term`: hold it for Up to recall (`#1816`). */
  rememberSearch(term: string): void;
  /** Up: the term one step older, holding `current` as the draft, or null (`#1816`). */
  historyOlder(current: string): string | null;
  /** Down: the term one step newer, or the draft past the newest, or null (`#1816`). */
  historyNewer(): string | null;
  /** The reader typed: any history walk is over (`#1816`). */
  historyReset(): void;
  /** Search further back from the field, where the step back offers it; whether it did. */
  searchOlderFromField(): boolean;
  /** Note which rows stand on screen before a typed search filters (`#1734`). */
  noteSearchScreen(): void;
  /** Land a newly typed search (`#1734`): stay on a visible hit, else go to the newest hits. */
  landSearchEntry(): void;
  /** Give the list on screen the focus, unless the reader is typing in a field still on screen. */
  settleFocus(): void;
  /** Keep a key from the browser's own default for it. */
  swallow(event: SearchKey): void;
}

/** The listeners, mounted. */
export interface FilterChips {
  /** `#2425`: the field's text was set by a control (the Dates panel): run it as if typed. */
  applyField(): void;
  /** Take every listener down again. */
  unmount(): void;
}

/** Mount the search's and the filter chips' listeners. */
export function mountFilterChips(deps: FilterChipsDependencies): FilterChips {
  const { listen, unmount } = createListening();
  const el = (id: string): HTMLElement => deps.byId(id);
  // `#129 message-search`. The glass is a toggle, and the second tap is the way out: a control that
  // only ever opens leaves the reader looking for a close button that is not on a phone keyboard.
  listen(el("search-toggle"), "click", () => deps.setSearchOpen(!deps.searchOpen()));
  // `#1968 vibe-talk-search-close-x`. The X on the right of the open bar: the same close the
  // magnifier's second tap and Escape make, through the same path, focus settled as Escape settles it.
  listen(el("search-close"), "click", () => {
    deps.setSearchOpen(false);
    deps.settleFocus();
  });
  // `#1853`: the Labels drop-down beside the glass owns Pinned now
  // (`createLabelsFilter`); this mount keeps the glass and the other toggles.
  // `#211 link-filter`. The same, for links.
  // `#1895`: the cards are filtered by the same act, at once — Links with no
  // query is the link listing, and it must not wait for a keystroke.
  listen(el("links-filter"), "click", () => {
    // Off: filter to whole messages with a hyperlink and pop the menu open.
    // On with the menu put away: bring the menu back. On with it open: off.
    if (deps.linksOnly() && deps.linksMenuOpen && !deps.linksMenuOpen()) deps.setLinksMenuOpen?.(true);
    else deps.setLinksOnly(!deps.linksOnly());
    if (deps.sideColumnUp()) deps.refilterSideCards();
  });
  for (const [id, set] of [["links-urls-only", deps.setLinksUrlsOnly], ["links-include-text", deps.setLinksIncludeText]] as const) {
    listen(el(id), "change", () => {
      set?.((el(id) as HTMLInputElement).checked);
      if (deps.sideColumnUp()) deps.refilterSideCards();
    });
  }
  listen<KeyboardEvent>(el("link-kinds"), "keydown", (event) => {
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation?.();
      deps.setLinksMenuOpen?.(false);
      el("links-filter").focus();
    }
  });
  if (typeof document !== "undefined") {
    listen(document, "pointerdown", (event: PointerEvent) => {
      if (!deps.linksMenuOpen?.()) return;
      const target = event.target as Node | null;
      const within = (root: HTMLElement): boolean => Boolean(target && typeof root.contains === "function" && root.contains(target));
      if (!within(el("link-kinds")) && !within(el("links-filter"))) deps.setLinksMenuOpen?.(false);
    }, { capture: true });
  }
  // `#3506 mobile-search-unread-only`. Unread only, and the cards
  // are filtered by the same act at once, as Links filters them: with
  // nothing typed this is the unread listing itself.
  listen(el("search-unread-only"), "click", () => {
    deps.setUnreadOnly?.(!deps.unreadOnly?.());
    if (deps.sideColumnUp()) deps.refilterSideCards();
  });
  // `#251 author-filter`. Everyone, Mine, Theirs, in turn.
  listen(el("author-filter"), "click", () => deps.cycleAuthorFilter());
  // `#212 link-filter`. And each kind of link under it, a toggle of its own.
  for (const { kind, chip } of LINK_KINDS) {
    listen(el(chip), "click", () => deps.setLinkKindShown(kind, deps.linkKindHidden(kind)));
  }
  // `#620 link-url-chip`. URL, first in that row: addresses or names.
  // `#266 link-filter-kinds`. The row of six scrolls sideways on a phone, and a browser scrolls it to a
  // button taking the focus only when none of that button shows: one cut off at the row's end stayed cut
  // off under Tab. So the button the focus reaches is brought wholly into the row, by Tab or by a tap.
  listen<FocusEvent>(el("link-kinds"), "focusin", (event) => {
    const target = event.target as HTMLElement | null;
    if (target) deps.intoView(target, "nearest", "nearest");
  });
  // Typed or cleared — by the keyboard, the field's own clear button, or a paste — the text is a filter
  // change, and the reader's message stays where it is on the screen (`#243 filter-keeps-selection`).
  // `#212 link-filter`, from review: text that matches nothing takes the reader to the sentence saying
  // so, and text that matches again puts back the message they were on before it.
  // The field's text changed — typed, or a history term recalled into it (`#1816`): the one
  // filter change both arrive as, so a recalled term filters exactly as if typed.
  function fieldChanged(immediate = false): void {
    // `#1734 vibe-talk-search-view-scroll-default`. Which rows stand on screen
    // is read before the filter moves them: "on screen" names the screen the
    // reader was looking at when they typed, not the compacted list after.
    deps.noteSearchScreen();
    // `#1913 vibe-talk-search-typing-lag`: inside the input event only the cheap work runs —
    // the query itself, the fast visibility pass from cached folded text, and arming the mark
    // timer. The full filter change (place-keeping layout reads, thread/link lookups, seams,
    // tallies, the server ask) is deferred until the typing pauses, so a keystroke never waits
    // on O(messages) work. Without the fast/deferred pair (a test double) the full change runs
    // at once, exactly as before.
    deps.setQuery((el("search-field") as HTMLInputElement).value);
    // `#249 search-highlight`. Cleared — no word left to find — the marks go with the words, in this
    // one redraw; otherwise they follow once the typing pauses (`searchField.marked()`).
    // `#2423`: the field emptied is the search cleared (asked once; see the fast pass below).
    const clearing = !deps.searchTyped(deps.query());
    if (clearing) deps.setMarked(deps.query());
    const fullChange = (): void => {
      // `#262 search-load-older`. The first term typed, or the last taken away, may make Hide read step
      // aside or come back (`liftingHideRead`).
      deps.keepingFilterPlace(() => deps.liftingHideRead(() => {
        deps.renderEveryColumnsTools();
        if (deps.sideColumnUp()) deps.refilterSideCards();
      }));
      // `#1734 vibe-talk-search-view-scroll-default`. After the place-keeper has
      // put the reader back, a newly entered search lands: on a hit already on
      // screen nothing moves; with none on screen the reader goes to the foot,
      // where the most recent hits stand.
      deps.landSearchEntry();
    };
    // `#3217 vibe-talk-search-typing-again`: the split stands for every list, not one
    // over 200 DOM rows. Residency (`#2427`, `#2862`) keeps 150 rows on a phone and 200
    // on a desk, so the old threshold put the full pass — seams, reply arrows, tallies,
    // the server ask — back inside every keystroke of an ordinary channel, which is the
    // lag the owner reported again. A short list's full pass is cheap, but cheap is not
    // free on a phone, and nothing about typing needs it before the pause. The fast
    // visibility pass itself still stands only over a long list, where it was proved
    // to hold the reader (`#2257`); an ordinary resident list simply keeps its rows
    // until the settled pass, so no result is shown before the page has it and the
    // place-keeper measures exactly what the immediate pass used to measure.
    // `#2423` (owner 2026-11-27, rule 370): the field emptied is the search cleared, one key and no
    // typing to keep pace with: its full change runs at once, so the place-keeper measures the message
    // the reader found while the search's rows still stand, before the hidden rows come back around it.
    let bigList = false;
    try {
      const log = el("discord-log") as HTMLElement & { children?: { length: number } };
      bigList = (log.children?.length ?? 0) > 200;
    } catch (_error) {
      bigList = false;
    }
    if (!immediate && !clearing && deps.applySearchFast && deps.deferFullSearch) {
      if (bigList) deps.applySearchFast();
      // `#1984 vibe-talk-search-typing-changed-only`: mark and full are one settled pass — the
      // typed words become the marked words inside it, so no separate mark timer lands between
      // keys, and the marks it draws are the settled query's, exactly as the two passes drew them.
      deps.deferFullSearch(() => {
        // A long list coalesces marks into the settled pass (`#1984`); an ordinary
        // one keeps the order it always had — the pass, then its marks — so the
        // place-keeper never measures a list the marks have just grown.
        if (bigList) deps.setMarked(deps.query());
        fullChange();
        if (!bigList) deps.markSearchSoon();
      });
    } else {
      fullChange();
      deps.markSearchSoon();
    }
  }
  listen(el("search-field"), "input", () => {
    // `#1816 vibe-talk-search-history-up-arrow`. Typing ends any history walk: what stands in
    // the field now is the draft the next Up holds.
    deps.historyReset();
    fieldChanged();
  });
  // Escape closes AND clears, which is the same act — see `setSearchOpen`. It is the gesture a
  // desktop reader reaches for without being told, and the only one a keyboard has. `#224
  // keyboard-shortcuts`: and the reader is put back on the list, rather than on a field that has just
  // gone; handled here, so the page's own listener (`keyDispatch.onPageKey`) leaves it alone. Not while an input
  // method composes, whose Escape is its own.
  listen<KeyboardEvent>(el("search-field"), "keydown", (event) => {
    // `#249 search-highlight`. Enter — a phone keyboard's Search — is the reader saying the words are
    // typed: the hits are marked now rather than when the pause would have.
    if (event.key === "Enter" && !event.isComposing) {
      deps.flushFullSearch?.();
      deps.markSearchNow();
      // `#1816 vibe-talk-search-history-up-arrow`. Enter runs the search: its words are held
      // for Up to recall, newest first.
      deps.rememberSearch((el("search-field") as HTMLInputElement).value);
      // `#262 search-load-older`. And it searches further back, where the step back offers that.
      if (deps.searchOlderFromField()) deps.swallow(event);
    }
    // `#1816 vibe-talk-search-history-up-arrow`. Up and Down walk the terms run before, like
    // shell history: Up holds what is typed as the draft, Down past the newest term gives it
    // back. The key is swallowed only when a term (or the draft) actually lands in the field,
    // so with nothing to recall the caret keeps its own meaning for the key. A recalled term
    // is applied as if typed, through the one filter change.
    if ((event.key === "ArrowUp" || event.key === "ArrowDown") && !event.isComposing) {
      const field = el("search-field") as HTMLInputElement;
      const term = event.key === "ArrowUp" ? deps.historyOlder(field.value) : deps.historyNewer();
      if (term !== null) {
        field.value = term;
        // One deliberate key, as a Dates choice is: it applies at once.
        fieldChanged(true);
        deps.swallow(event);
      }
    }
    if (event.key === "Escape" && !event.isComposing) {
      deps.historyReset();
      deps.setSearchOpen(false);
      deps.settleFocus();
      deps.swallow(event);
    }
  });
  return { applyField: () => { deps.historyReset(); fieldChanged(true); }, unmount };
}
