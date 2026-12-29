// The search bar opened and closed (`#624 voice-page-modularity`, moved from the legacy
// script): closing it clears the query and the filters that live in it, inside the
// filter-kept place. Words and order are as they were in the script. The field, the
// place-keeping and the renders are the page's, handed in.

import type { ElementById } from "../dom/index.ts";
import type { SearchFieldLike } from "./searchrows.ts";

/** The search field, as opening and closing it uses it. */
export interface SearchFieldControl extends SearchFieldLike {
  setOpen(open: boolean): void;
  setQuery(query: string): void;
  setMarked(marked: string): void;
}

/** What opening and closing the search bar asks of the page. */
export interface SearchOpenDependencies {
  /** `clearing` (`#2423`): the change clears the search's words, so the place-keeper measures the
   * message found among its results before the rows come back. */
  keepingFilterPlace(act: () => void, tapped?: HTMLElement | null, clearing?: boolean): void;
  /**
   * `#1968 vibe-talk-search-close-x`: put the reader back where a typed search's entry
   * landing took them from, after the bar has closed. Absent: closing keeps the place
   * the close itself kept, as before.
   */
  restoreEntryPlace?(): void;
  searchField: SearchFieldControl;
  markSearchSoon(): void;
  el<K extends string>(id: K): K extends keyof ElementById ? ElementById[K] : HTMLElement;
  setLinksOnly(on: boolean): void;
  setPinnedOnly(on: boolean): void;
  /** `#1852`: Whole threads lives in this bar too, and goes with it on close. */
  setEntireThreads(on: boolean): void;
  /** `#3506`: Unread only lives in this bar too, and goes with it on close. Optional for doubles. */
  setUnreadOnly?(on: boolean): void;
  /** `#1853`: shut the Labels drop-down with its bar. Optional for doubles. */
  closeLabelsPanel?(): void;
  setAuthorFilter(author: string): void;
  hidingRead(): boolean;
  holdingReader(act: () => void): void;
  renderControlBar(): void;
  renderChannelFreshness(): void;
  eachColumn(act: () => void): void;
  renderCachedTimeline(): void;
  renderScrollTools(): void;
  sideColumnUp(): boolean;
  refilterSideCards(): void;
  /** `#2251`: name the view the field searches, as it opens. Optional for doubles. */
  renderSearchScope?(): void;
  /** `#3217`: run the opening's heavy drawing once typing pauses; typing replaces it. */
  deferFullSearch?(fn: () => void): void;
  /** `#3217`: drop a pending settled pass; the close draws the list itself. */
  cancelFullSearch?(): void;
}

/** The search bar opened and closed. */
export interface SearchOpen {
  setSearchOpen(open: boolean): void;
  showSearchOpen(open: boolean): void;
}

/** The search bar's opening and closing over `deps`. */
export function createSearchOpenControl(deps: SearchOpenDependencies): SearchOpen {
  function setSearchOpen(open: boolean): void {
    if (!open) {
      deps.cancelFullSearch?.();
      deps.keepingFilterPlace(() => showSearchOpen(false), null, true);
      // `#1968`: only after the bar has folded and every row is back may the entry's
      // place be restored — placing it over a still-filtered list would look for the
      // anchor among the hits.
      deps.restoreEntryPlace?.();
      return;
    }
    showSearchOpen(true);
  }

  /** `setSearchOpen`, without holding the reader's place. */
  function showSearchOpen(open: boolean): void {
    // `#262 search-load-older`. Closed over a filter choosing rows, Hide read comes back (`hidingRead`).
    const wasHidingRead = deps.hidingRead();
    deps.searchField.setOpen(open);
    if (!open) {
      deps.searchField.setQuery("");
      // `#249 search-highlight`. And its marks, at once.
      deps.searchField.setMarked("");
      deps.markSearchSoon();
      deps.el("search-field").value = "";
      // `#206 pin-message`. The Pinned filter lives in this bar, and goes with it for the reason the
      // query does: a filter left on behind a control that is no longer on screen is the state this
      // feature must never be in. `#211 link-filter`: so does Links. Placed once, for the whole of
      // closing, by `keepingFilterPlace`.
      deps.setLinksOnly(false);
      deps.setPinnedOnly(false);
      // `#1852`: so does Whole threads — reading or replying never touches it,
      // only closing the bar (or the toggle itself) turns it off.
      deps.setEntireThreads(false);
      // `#3506`: so does Unread only — a list quietly missing everything
      // read, behind a control that isn't on screen, is exactly the state
      // this bar's filters must never leave behind.
      deps.setUnreadOnly?.(false);
      // `#1853`: and its Labels drop-down, panel and all.
      deps.closeLabelsPanel?.();
      // `#251 author-filter`. And whose messages.
      deps.setAuthorFilter("everyone");
    }
    deps.el("search-toggle").setAttribute("aria-pressed", open ? "true" : "false");
    // `#197 floating-search`. The open bar floats over the top of the list, and web/voice.css keys
    // two things off this: the bar's own shape, and the room the list makes for it at its head so
    // the first match is never underneath. That room is added ABOVE a reader who may have scrolled
    // down, which is exactly the change `holdingReader` exists for.
    deps.holdingReader(() => {
      if (open) deps.el("screen-main").setAttribute("data-searching", "");
      else deps.el("screen-main").removeAttribute("data-searching");
      // `#2283 vibe-talk-root-has-rules`. The same fact on the frame, for the status
      // pill's raise, which stands outside the screen it used to search for this.
      try {
        deps.el("frame-body").toggleAttribute("data-searching", open);
      } catch {
        // A host without the frame keeps the screen's own mark.
      }
      // `#3506`: inside the hold, because this render is what says
      // whether Labels stands, and the bar's second row is priced from
      // that. Rendered after the hold, the row's 51px landed above a
      // scrolled reader with nothing keeping their place — the old sheet
      // hid it by pricing a second row whether Labels stood or not,
      // which is what left the call view paying for one.
      deps.renderControlBar();
    });
    // The pill shares the line the bar grows along, and gives way to it.
    deps.renderChannelFreshness();
    // Both columns: there is one search bar. `#229 desktop-two-column`.
    const draw = (): void => {
      if (deps.hidingRead() !== wasHidingRead) deps.eachColumn(deps.renderCachedTimeline);
      deps.eachColumn(deps.renderScrollTools);
      if (deps.sideColumnUp()) deps.refilterSideCards();
    };
    if (open && deps.deferFullSearch) {
      // `#3217 vibe-talk-search-typing-again`: the field takes the focus first, and the
      // tools, seams and cards the opening redraws wait for the same pause a typed term
      // waits for. Typing replaces this pending drawing with the search's own settled
      // pass, so activating search never blocks the first keystrokes, and no result is
      // shown before the page has it. Closing still draws at once: the reader is leaving.
      deps.renderSearchScope?.();
      deps.el("search-field").focus();
      deps.deferFullSearch(draw);
      return;
    }
    draw();
    if (open) {
      deps.renderSearchScope?.();
      deps.el("search-field").focus();
    }
  }

  return { setSearchOpen, showSearchOpen };
}
