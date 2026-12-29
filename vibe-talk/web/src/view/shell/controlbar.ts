// The control bar (`#58 control-bar`, `#59 text-entry-button`, `#60 canned-prompt-buttons`,
// `#83 channel-selector-in-bar`, `#129 message-search`, `#197 floating-search`, `#206
// pin-message`, `#211 link-filter`, `#212 link-filter`, `#251 author-filter`, `#241
// voice-composer`, `#820 voice-page-action-menu`, `#880 voice-page-menu-placement`; `#624
// voice-page-modularity`, moved from the legacy script into view/shell for the plan's step 17):
// which view each member of the pack belongs on, and what is on the bar right now. The bar is
// one strip with two possible parents; where it is (`barPlacement`) stays Settings'. The
// screens, the menus and the search are handed in; the words are the page's.

import { createPromotion } from "./promotion.ts";

/** What the control bar is handed by the page. */
export interface ControlBarDependencies {
  el(id: string): HTMLElement;
  screen(): string;
  view(): string;
  actionMenuOpen(): boolean;
  renderActionMenu(): void;
  screenHasTitle(screen: string): boolean;
  readAloudAgent(): unknown;
  columnsOffered(): boolean;
  promptsOpen(): boolean;
  setPromptsOpen(open: boolean): void;
  setActionMenuOpen(open: boolean): void;
  searchOpen(): boolean;
  renderLinkKinds(): void;
  barWhere(): string;
}

/** The control bar, as the page calls it. */
export interface ControlBar {
  renderControlBar(): void;
}

/**
 * WHICH VIEW each member of #bar-pack belongs on. A table, and every member needs a line in it.
 *
 * The bar is one strip on a 375px phone and the pack is the part of it that scrolls, so a member
 * that is on screen where it cannot act is not free — it costs the reachability of the members
 * beside it, which is the whole of `#83 channel-selector-in-bar`. The rule is therefore per member
 * and it follows WHERE THE MEMBER'S EFFECT LANDS:
 *
 *   * the channel picker names what the channel view is reading and which channel's documents
 *     Documents shows (`#3417`), and on the call view it names a channel you are not looking at;
 *   * Sumry and Blockers go out through `sendUserMessage`, which draws the line into the
 *     TRANSCRIPT and needs a live call. Offering them over the channel means tapping a button
 *     whose whole result appears on a screen you are not on. Writing INTO the channel is a
 *     different act with its own control — the reply on the row, `#51 reply-view`. Writing to the
 *     agent is not on the bar at all since `#241 voice-composer`: its box is in the transcript.
 *
 * There is no default. A member missing from this table is hidden everywhere and the page suite
 * says which one, because a silent default is how a member ends up on a view nobody chose for it —
 * and because the fit check below is only as good as this table is complete.
 */
export const PACK_VIEWS: Record<string, string[]> = {
  // `#1355 phone-bar-discuss-slot`: #audio-source lives in the hidable reader row on the
  // channel; over Documents it is a pack member again, where this entry prices it.
  "audio-source": ["docs"],
  // `#3417 docs-channel-filter`: one selector, in this place in both
  // views. Over Documents it scopes the list, All channels included;
  // the voice call isn't scoped by it, so it stays off that view.
  "discord-channel": ["discord", "docs"],
  // `gchat-thread-selector`. Main, All, or one thread of the channel picked beside it.
  "thread-select": ["discord"],
  // `#229 desktop-two-column`. One column or two, on the channel. Drawn only on a desk wide enough
  // for two (web/voice.css), so on a phone it costs the strip nothing.
  "column-toggle": ["discord"],
  // ONE LINE FOR ALL THE CANNED PROMPTS, which is the point of the tray: they used to be derived
  // into this table one entry each, and every prompt added took another slot off a strip already
  // priced to the edge of a 375px phone. The answer is the same for all of them anyway — every
  // one goes out through `sendUserMessage`, which draws into the transcript and needs a live call.
  "prompts-open": ["voice"],
  // `read-new`. What happens to an arriving channel message DURING A CALL, so it belongs where the
  // call is. It is on the strip at all because the tray gave the slot back — the owner asked for
  // this control in the same breath as asking for the tray, and the arithmetic is why one had to
  // precede the other.
  "read-new": ["voice"],
  // `catchup-side-agent`. Discuss summarizes the channel or thread on screen, so it
  // belongs on the channel view and nowhere else. `#1812`: over Documents the bar
  // keeps it hidden (the strip is priced to the edge); the menu's Discuss stands
  // there disabled with its reason instead — see `renderControlBar` below.
  "discuss-open": ["discord"],
};

/** Make the control bar from the page's screens, menus and search. */
export function createControlBar(deps: ControlBarDependencies): ControlBar {
  // `#1470 toolbar-dynamic-promotion`. Which menu actions also stand on the bar is
  // promotion's, decided from measured room; it refreshes below on every redraw of
  // the bar (dock/undock, columns, view) and watches the bar's size itself.
  const promotion = createPromotion({
    el: (id) => deps.el(id),
    screen: () => deps.screen(),
    view: () => deps.view(),
    renderActionMenu: () => deps.renderActionMenu(),
  });

  /**
   * What is ON the bar right now, and whether the header is worth a row.
   *
   * ONE function owns both, because they are the same question asked twice: `#59` and `#60` extend
   * this and nothing else. It used to live inline in `showScreen`, which is how a second caller ends
   * up with a different opinion about whether the gear is reachable.
   */
  function renderControlBar(): void {
    const main = deps.screen() === "main";
    // PER MEMBER, not the bar as a whole. The gear is reachable from the sign-in screen today and
    // must stay so — hiding the bar wholesale off the main screen would take it away.
    //
    // `#241 voice-composer`. NOTHING HERE DEPENDS ON WHETHER YOU ARE WRITING. `#59
    // text-entry-button` made text entry a mode of this bar, which hid the switch, the gear and every
    // other member while it was on; the owner's report was exactly that — "when I press Type to type
    // to the agent... then the UI shifts and I lose the toggle". The message box is in the call's
    // transcript now, so the switch is on the main screen in every state, a call and a draft included.
    deps.el("view-switch").hidden = !main;
    // `#2283 vibe-talk-root-has-rules`. The switch standing IN its bottom mount, marked
    // on the mount beside the switch's own `hidden`: the pane's kept room beside it reads
    // the mount's mark instead of re-searching the bar for the switch on every toggle.
    // In the header home the switch stands but the mount is empty, and no room is kept.
    try {
      deps.el("control-bar-bottom").toggleAttribute("data-switch", main && deps.barWhere() !== "top");
    } catch {
      // A host without the mount keeps the switch's own drawing.
    }
    // `#820 voice-page-action-menu`. The list's actions: Expand or Collapse all, on the call's transcript as on
    // the channel, and Summaries and Hide reader on the channel. Beside the switch, on the main screen as it is
    // (`#880 voice-page-menu-placement`).
    deps.el("action-menu-open").hidden = !main;
    deps.el("reader-toggle").hidden = deps.view() !== "discord";
    deps.el("autoplay-toggle").hidden = deps.view() !== "discord";
    // `#1545 hamburger-show-hidden-list-only`. The Reader box holds only those
    // two toggles; off the channel it would stand in the menu empty.
    try {
      deps.el("reader-box").hidden = deps.view() !== "discord";
    } catch {
      // A host without the box keeps the toggles' own drawing.
    }
    // `catchup-side-agent`. Discuss in the menu, on the channel's view as reading is.
    // `#1812`: over Documents it stands there too, disabled with its reason
    // (drawn by the Discuss view); promotion keeps the same line after this.
    deps.el("discuss-menu-open").hidden = deps.view() !== "discord" && deps.view() !== "docs";
    // `#1265 documents-star-hide`; `#1545`: Show hidden, on the Documents
    // LIST only — the reader (docs-reader up) has no list to unhide into.
    let docsReaderUp = false;
    try {
      docsReaderUp = !deps.el("docs-reader").hidden;
    } catch {
      // A host without the reader keeps the view's own drawing.
    }
    deps.el("docs-show-hidden").hidden = deps.view() !== "docs" || docsReaderUp;
    if (deps.actionMenuOpen()) deps.renderActionMenu();
    // `#1355 phone-bar-discuss-slot`: the audio toggle in the reader row on the channel,
    // and back in the pack over Documents, whose reader hides that row. Only where a
    // configured agent makes it a choice.
    try {
      const audio = deps.el("audio-source");
      const inDocs = deps.view() === "docs";
      // With a document open the audio toggle joins the reader's controls
      // (`#1544`, the desktop Reader box); over the Documents list it stays
      // in the bar, whose reader row is hidden there.
      let readerOpen = false;
      try {
        readerOpen = inDocs && !deps.el("docs-reader").hidden;
      } catch {
        readerOpen = false;
      }
      const home = inDocs && !readerOpen ? deps.el("bar-pack") : deps.el("control-pane");
      if (audio.parentNode !== home) {
        if (inDocs) home.appendChild(audio);
        else home.insertBefore(audio, deps.el("read-speed"));
      }
      audio.hidden = !main || !["discord", "docs"].includes(deps.view()) || deps.readAloudAgent() === null;
    } catch {
      // A host without the reader row keeps the bar's own drawing of the toggle.
      deps.el("audio-source").hidden = !main || !["discord", "docs"].includes(deps.view()) || deps.readAloudAgent() === null;
    }
    deps.el("open-settings").hidden = deps.screenHasTitle(deps.screen());
    // `#2001`: the Documents Downloaded/Starred pair stands left of the
    // hamburger, out of the pack; it belongs on the Documents view alone.
    // The reader hides it by CSS (`21-documents.css`), as it has no list.
    try {
      deps.el("docs-downloaded-toggle").hidden = !main || deps.view() !== "docs";
      deps.el("docs-starred-toggle").hidden = !main || deps.view() !== "docs";
    } catch {
      // A host without the pair keeps the bar as it was.
    }
    // The pack, by the same rule and as a LOOP rather than by name: `#60 canned-prompt-buttons` adds
    // members here, and a member added later is decided by the same line as the rest.
    //
    // WHICH VIEW each member belongs on is read out of `PACK_VIEWS` — a table, so that adding a
    // member is an entry rather than a branch, and so that "does the bar fit on a 375px phone"
    // is a question something can be asked. A member with no entry is a mistake rather than a
    // default: see the loop below.
    for (const member of deps.el("bar-pack").children as unknown as HTMLCollectionOf<HTMLElement>) {
      // `#1781 vibe-talk-first-run-welcome-channel-default`. A promoted menu item stands in
      // the pack by promotion's leave, and its `hidden` is its own renderer's (promotion
      // never writes it). Hiding it here by view — it has no PACK_VIEWS entry — stranded it:
      // the next refresh demoted it back to the menu still hidden, and only a view switch's
      // call-controls render ever unhid it, which a reader who lands on the Channel (the
      // default now) may never make.
      if (member.classList && member.classList.contains("promoted-action")) continue;
      const views = PACK_VIEWS[member.id] || [];
      const unavailable = (member.id === "audio-source" && deps.readAloudAgent() === null) ||
        (member.id === "column-toggle" && !deps.columnsOffered());
      member.hidden = unavailable || !main || !views.includes(deps.view());
    }
    // A menu whose button has gone must go with it. Leaving Voice or leaving the main screen takes
    // the opener off the strip, and a tray left standing under a button that is no longer there is an
    // orphan floating over the channel — and, worse, still clickable.
    if (deps.el("prompts-open").hidden && deps.promptsOpen()) {
      deps.setPromptsOpen(false);
    }
    // `#820 voice-page-action-menu`. The same for the channel's action menu.
    if (deps.el("action-menu-open").hidden && deps.actionMenuOpen()) deps.setActionMenuOpen(false);
    const members = [
      deps.el("open-settings"),
      deps.el("action-menu-open"),
      deps.el("view-switch"),
      ...(deps.el("bar-pack").children as unknown as HTMLCollectionOf<HTMLElement>),
    ];
    // `#129 message-search`. On the main screen and nowhere else: there is nothing to filter on
    // Settings or Help, and on the sign-in screen there is nothing at all. Not
    // suppressed by the bar's placement either: since `#197 floating-search`
    // the glass and its field float over the top of the LIST, so they never compete with the bar
    // for width — in the dock or in the header.
    deps.el("search-toggle").hidden = deps.screen() !== "main";
    deps.el("search-field").hidden = deps.el("search-toggle").hidden || !deps.searchOpen();
    // `#2927 goto-message`. Beside the glass in the open bar, as Labels and the
    // calendar stand: floating beside the closed glass it took the glass's
    // corner (`#197 floating-search`) and stood it over the thread list's
    // heading. From the call's view or Documents the reader opens the bar
    // first, and the box's jump still brings the channel's view up.
    deps.el("goto-message-open").hidden = deps.el("search-field").hidden;
    // `#1968 vibe-talk-search-close-x`. The X stands only while the bar is open.
    deps.el("search-close").hidden = deps.el("search-field").hidden;
    deps.el("search-count").hidden = deps.el("search-field").hidden;
    // `#206 pin-message`, a Labels drop-down since `#1853`. Beside the glass while the bar is
    // open, and over the channel only: a pin is a channel message, and the call's transcript
    // has none to filter to. Its panel goes with the button.
    deps.el("labels-button").hidden = deps.el("search-field").hidden || deps.view() !== "discord";
    // `#2283 vibe-talk-root-has-rules`. The same fact on the screen, beside the button's
    // own `hidden`: the searching layout reads it there instead of re-searching the
    // screen for the button on every toggle.
    try {
      deps.el("screen-main").toggleAttribute("data-labels", !deps.el("labels-button").hidden);
    } catch {
      // A host without the screen keeps the button's own drawing.
    }
    if (deps.el("labels-button").hidden) deps.el("labels-panel").hidden = true;
    // `#2425 vibe-talk-search-date-filter`. The calendar, over the channel only as Labels is, and
    // the hint under the bar with it (it floats and takes no room); the panel goes with its button.
    deps.el("search-dates").hidden = deps.el("labels-button").hidden;
    if (deps.el("search-dates").hidden) deps.el("search-dates-panel").hidden = true;
    deps.el("search-date-hint").hidden = deps.el("search-dates").hidden;
    // `#211 link-filter`. Beside Pinned while the bar is open, and over the call view as well: it
    // filters what the search filters, and a turn can hold a link as a channel message can.
    deps.el("links-filter").hidden = deps.el("search-field").hidden;
    // `#251 author-filter`. Whose messages, left of Links, over the call view as well: a turn is yours
    // or the agent's as a channel message is.
    deps.el("author-filter").hidden = deps.el("search-field").hidden;
    // `#1852 vibe-talk-search-whole-threads-toggle`. Whole threads beside Pinned while the bar is
    // open, and over the channel only: it widens a hit to its thread, and the call has no threads.
    deps.el("search-entire-threads").hidden = deps.el("search-field").hidden || deps.view() !== "discord";
    // `#3506 mobile-search-unread-only`. Unread only beside the
    // calendar while the bar is open, and over the channel only: a call
    // turn and a document have no read state for it to ask about.
    deps.el("search-unread-only").hidden = deps.el("search-field").hidden || deps.view() !== "discord";
    // `#212 link-filter`. The kinds of link under it go with it.
    deps.renderLinkKinds();
    // The bar used to yield the header row to an open search field when the reader had moved it up
    // there, because the two were sharing one 375px row. The field is not in that row any more, so
    // the bar stays where the reader put it, searching or not.
    deps.el("control-bar").hidden = members.every((member) => member.hidden);
    // The header collapses when it holds nothing. With the bar at the bottom that is the ordinary
    // case on the main screen, and an empty 2.4rem strip across the top of a phone is exactly the
    // real estate `#58 control-bar` exists to reclaim. It is a hide of the whole grid row, so the
    // body grows into it rather than leaving a band of empty panel.
    //
    // `#129 message-search` put its glass in the strip's corner and so kept the row on every main
    // screen, on the argument that a strip holding a control is not an empty one. The owner's verdict
    // on the result was "wasteful": a full-width band bought for one small icon. `#197
    // floating-search` floats the glass over the list beside the freshness pill instead, and the
    // header is back to costing a row only when it has a title, a way back, or the bar to carry.
    deps.el("topbar").hidden =
      deps.el("close-settings").hidden &&
      deps.el("topbar-title").hidden &&
      (deps.barWhere() !== "top" || deps.el("control-bar").hidden);
    // `#1470 toolbar-dynamic-promotion`. Last, after every member's `hidden` above is
    // fresh: promotion reads that availability and the pack's measured room, and
    // moves what fits onto the bar (and only there — never in both places).
    promotion.refresh();
  }


  return { renderControlBar };
}
