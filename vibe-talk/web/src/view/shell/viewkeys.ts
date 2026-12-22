// The keys for the views, the filters and Undo (`#281 view-keys`, `#525 cmd-0-voice-view`, `#432 read-mode-unify`,
// `#443 undo-key-general`; `#624 voice-page-modularity`, moved from the legacy script into view/shell for the
// plan's step 17): Ctrl+0 to Ctrl+4, h, Shift+P, Shift+L and the author filter's key, and z. The views, the
// filters, the read modes and every undo offer are the page's.

import type { Screens } from "./screens.ts";

/** The four views Ctrl+1 to Ctrl+4 choose, in the picker's order. */
export type ViewChoice = "main" | "flat" | "threads" | "columns";

/** An undo on offer, as far as the key reads it: when it was made. */
export interface UndoOfferStamp {
  /** Its undo stamp; an offer from before the stamps has none, and counts oldest. */
  readonly at?: number;
}

export interface ViewKeysDependencies<Column> {
  /** Which screen is up, the screen Settings was opened over, and the view of the main screen. */
  readonly screens: Pick<Screens, "screen" | "beforeSettings" | "view">;
  /** Whether the code is working in the right column. */
  inSide(): boolean;
  /** The left column. */
  mainColumn(): Column;
  /** Run `act` in `column`, and what it returned. */
  inColumn<T>(column: Column, act: () => T): T;
  /** Leave Settings or Help, as their Back button does. */
  closeSettings(): void;
  /** Show the major view `view` — the call's, the channel's, Documents or Transcripts (`chooseMajorView`). */
  showMajorView(view: "voice" | "discord" | "docs" | "transcripts"): void;
  /** The channel chosen, or a value that is not one. */
  selectedChannelId(): unknown;
  /** Whether the list of the channel is the one on screen. */
  channelOnScreen(): boolean;
  /** Whether the reader can see the channel in the column being worked on (`#3359`). */
  channelInSight(): boolean;
  /** Choose the view `which` (`chooseView`). */
  chooseView(which: ViewChoice): void;
  /** Whether the Transcripts overlay is the view on screen, and leaving it (`#1886` addendum-1). */
  transcriptsOpen?(): boolean;
  closeTranscripts?(reply?: "ask" | "keep" | "down"): void;
  /** Two columns held over Transcripts' close and their own entry together
   * (`#3359` review); optional for doubles. */
  holdingPendingReply?<T>(act: () => T): T;
  /** Settle the focus after the view changes. */
  settleFocus(): void;
  /** Whether the read toggle button is hidden. */
  readModeHidden(): boolean;
  /** The read toggle button's own act. */
  cycleReadMode(): void;
  /** What the status line says of the read mode now. */
  readModeSaid(): string;
  /** Say `text` on the status line. */
  setStatus(text: string): void;
  /** Whether the thread list covers the left column. */
  threadListOnScreen(): boolean;
  /** Whether the search bar is open, and opening it. */
  searchOpen(): boolean;
  setSearchOpen(open: boolean): void;
  /** Whether the Pinned filter is on, and turning it on or off. */
  pinnedOnly(): boolean;
  setPinnedOnly(on: boolean): void;
  /** Whether the Links filter is on, and turning it on or off. */
  linksOnly(): boolean;
  setLinksOnly(on: boolean): void;
  /** The author filter's next step. */
  cycleAuthorFilter(): void;
  /** Give the focus to the channel's list. */
  focusChannelList(): void;
  /** The offer the last Done's Undo chip makes, or null; and taking it back. */
  doneOffer(): UndoOfferStamp | null;
  undoDone(): void;
  /** The offer a send dismissed from the outbox makes, or null; whether its copy is still held; and putting it back. */
  sendOffer(): (UndoOfferStamp & { readonly id: string }) | null;
  sendHeld(id: string): boolean;
  putBackSend(id: string): void;
  /** The offer a removed bookmark makes, or null; the channel on screen; and putting it back. */
  bookmarkOffer(): (UndoOfferStamp & { readonly channel: string }) | null;
  currentChannelId(): string;
  undoBookmarkRemoval(): void;
}

/** The keys. Each returns whether it did anything, as a binding of the keymap does. */
export interface ViewKeys {
  /**
   * Ctrl+0 (Cmd+0 on an Apple keyboard): the voice (call) view, as the view switch goes there.
   * `#525 cmd-0-voice-view`. The owner, 2026-10-25: "Cmd-0 go to voice view. We have these great
   * constant time shortcuts to jump to views Cmd-1 thru Cmd-4.. but what about voice channel?
   * Make that Cmd-0."
   *
   * The rules of Ctrl+1 to Ctrl+4, mirrored: a chord, so it fires in a message box and in the
   * search; from Settings and Help opened over the main screen, which it closes; a held key's
   * repeats taken but choosing nothing; and where it can choose nothing (the sign-in screen)
   * it is left to the browser, whose own Ctrl+0 is its zoom reset — kept from the browser only
   * when the page takes the chord, as 1 to 4 keep its tab switch. No channel need be chosen:
   * the call's view is not a view of one. Already there, it is taken and stays.
   */
  voiceFromKeyboard(repeat: boolean): boolean;
  /**
   * Ctrl+1 to Ctrl+4 (Cmd on an Apple keyboard): Main, All, the thread list, and two columns, the four
   * views in the picker's order (`chooseView`). `#281 view-keys`. The owner, 2026-10-13: "Change the 1 2
   * 3 keystrokes ... so it is Cmd-1 through Cmd-3. It should work irrespective of whether we have the
   * text box selected etc. ... TBH I think two column view should just be Cmd-4 as the 4th view."
   *
   * A chord, so it fires in a message box and in the search as it does anywhere else, and types nothing
   * there; and from Settings and Help, which are left as their Back leaves them — and a reply open in a
   * list is put down as a draft, for any view but two columns, which keep it (`chooseView`, `#277
   * reply-in-column`) — and from the call's view and from Documents, which give way to the channel by
   * name (`showMajorView`): a two-way toggle from Documents lands on the call's view and chooses
   * nothing, which is how Cmd+2 read as broken there (`#2107`). Its
   * default is kept from the browser — in Chromium that is the tab switch, which it hands the page first
   * (`IDC_SELECT_TAB_*` is not among the shortcuts it reserves) — whenever it chose a view, and on a held
   * key's repeats, which choose nothing. Where no view can be chosen (the sign-in screen, no channel) it is
   * left to the browser.
   *
   * THE BARE 1, 2 AND 3 ARE RETIRED. Kept beside the chords they would have had to change meaning — 2
   * was the Threads screen and 3 was All — and a key that silently does the other thing is worse than
   * one that does nothing; a reader who wants a view has one chord for it, from anywhere.
   */
  viewFromKeyboard(which: ViewChoice, repeat: boolean): boolean;
  /**
   * Ctrl+5 and Ctrl+9 (Cmd on an Apple keyboard): Documents, the third major view, as the view switch
   * goes there. They were the view selector's own listener; they are the keymap's now, so the list of
   * keys and the hover hints read the same binding dispatch does (`#2107 vibe-talk-shortcut-hover-hints`).
   * The rules of Ctrl+0, mirrored: a chord, so it fires in a message box and in the search; from
   * Settings and Help opened over the main screen, which it closes; a held key's repeats taken but
   * choosing nothing; where no major view can be chosen (the sign-in screen) it is left to the browser.
   * Already there, it is taken and stays. No channel need be chosen: Documents is not a view of one.
   */
  docsFromKeyboard(repeat: boolean): boolean;
  /**
   * Ctrl+7 (Cmd+7 on an Apple keyboard): Transcripts, as the mode popup goes there (`#3359
   * vibe-talk-mode-popup`). Ctrl+6 stays reserved for Shell (`#2865`) and Ctrl+8 is Discuss,
   * so 7 is the digit the top-level modes had left. The rules of Ctrl+0, mirrored, with one
   * more: no channel need be chosen, since the Transcripts index is cross-channel, but the
   * channel pane it stands in wants a channel to read behind it all the same. Already
   * there, it is taken and stays.
   */
  transcriptsFromKeyboard(repeat: boolean): boolean;
  /**
   * h: the cycle of the read toggle: Show read and Fold read in turn (`#1168 read-toggle-two-way`). The button's own act
   * (`cycleReadMode`), so the key, the button's words and the list are one state; and said on the status
   * line, as the button is not where the reader's eyes are. `#432 read-mode-unify`.
   */
  readModeFromKeyboard(): boolean;
  /**
   * Shift+P and Shift+L: the Pinned and Links filters, which live in the search bar. So the bar opens
   * with them, as a filter in force must be on screen (`setSearchOpen`), and the focus goes back to the
   * list, where the reader is going to read what is left.
   */
  filterFromKeyboard(which: string): boolean;
  /**
   * z, and Ctrl+Z (Cmd+Z on a Mac) outside a text field: undo the newest thing that can still be
   * taken back, whatever kind it is — a Done, a send dismissed from the outbox, a bookmark taken
   * away. The owner: "if we have an undo keystroke it should be a general undo action that applies
   * to anything that we can undo and anything that pops up an undo chip." Pressed again it takes the
   * next one back, while its chip is still up.
   */
  undoFromKeyboard(): boolean;
}

export function createViewKeys<Column>(deps: ViewKeysDependencies<Column>): ViewKeys {
  const screens = deps.screens;

  function voiceFromKeyboard(repeat: boolean): boolean {
    if (deps.inSide()) return deps.inColumn(deps.mainColumn(), () => voiceFromKeyboard(repeat));
    const covering = screens.screen() === "settings" || screens.screen() === "help";
    if (!(screens.screen() === "main" || (covering && screens.beforeSettings() === "main"))) {
      return false;
    }
    if (repeat) return true;
    if (covering) deps.closeSettings();
    if (screens.view() !== "voice") deps.showMajorView("voice");
    return true;
  }

  function docsFromKeyboard(repeat: boolean): boolean {
    if (deps.inSide()) return deps.inColumn(deps.mainColumn(), () => docsFromKeyboard(repeat));
    const covering = screens.screen() === "settings" || screens.screen() === "help";
    if (!(screens.screen() === "main" || (covering && screens.beforeSettings() === "main"))) {
      return false;
    }
    if (repeat) return true;
    if (covering) deps.closeSettings();
    if (screens.view() !== "docs") deps.showMajorView("docs");
    return true;
  }

  function transcriptsFromKeyboard(repeat: boolean): boolean {
    if (deps.inSide()) return deps.inColumn(deps.mainColumn(), () => transcriptsFromKeyboard(repeat));
    const covering = screens.screen() === "settings" || screens.screen() === "help";
    if (!(screens.screen() === "main" || (covering && screens.beforeSettings() === "main"))) {
      return false;
    }
    if (repeat) return true;
    if (covering) deps.closeSettings();
    if (screens.view() !== "discord" || !(deps.transcriptsOpen && deps.transcriptsOpen())) {
      deps.showMajorView("transcripts");
      // The pane may not have changed, so `showView` may not have settled the focus.
      deps.settleFocus();
    }
    return true;
  }

  function viewFromKeyboard(which: ViewChoice, repeat: boolean): boolean {
    // A view is the page's, whichever column the keys are in.
    if (deps.inSide()) return deps.inColumn(deps.mainColumn(), () => viewFromKeyboard(which, repeat));
    const channel = String(deps.selectedChannelId() || "");
    const covering = screens.screen() === "settings" || screens.screen() === "help";
    // Settings and Help are left for the screen they were opened over, which is the channel's only when
    // that is the main screen.
    if (!channel || !(screens.screen() === "main" || (covering && screens.beforeSettings() === "main"))) {
      return false;
    }
    if (repeat) return true;
    if (covering) deps.closeSettings();
    // The channel's view by name, never a two-way toggle: from Documents a toggle lands on Voice,
    // the channel never comes on screen, and the chord chose nothing (`#2107`).
    if (screens.view() !== "discord") deps.showMajorView("discord");
    if (!deps.channelOnScreen()) return false;
    // `#1886` addendum-1 (owner thread 214): the view keys choose a
    // channel view, so from the Transcripts overlay they must leave it
    // first - as picking the view in the picker does. Without this the
    // chord chose the view underneath and the overlay stayed up, so
    // Cmd-2 in particular appeared to do nothing there.
    const choose = (): void => {
      if (deps.transcriptsOpen && deps.transcriptsOpen() && deps.closeTranscripts) {
        // Two columns keep the reply waiting through the close, and the
        // scope asks once the layout stands — narrow, where it never
        // moves, included. Every other view the reader chose puts a
        // waiting reply down (`#3359` review).
        deps.closeTranscripts(which === "columns" ? "keep" : "down");
      }
      deps.chooseView(which);
    };
    // One scope over the close and the columns together, as the picker's
    // is: the close alone held nothing the destination could release.
    if (which === "columns" && deps.holdingPendingReply) deps.holdingPendingReply(choose);
    else choose();
    deps.settleFocus();
    return true;
  }

  function filterFromKeyboard(which: string): boolean {
    // The bar and its Pinned filter are the left column's, whichever column the keys are in. `#229`.
    if (deps.inSide()) return deps.inColumn(deps.mainColumn(), () => filterFromKeyboard(which));
    // Over the thread list on its own they would filter the column behind it (`#281 view-keys`),
    // so that gate keeps the layout rather than the sight of it. The other asks this column's
    // sight, now that a key from the right has come back to the left (`#3359`): the filters are
    // the left bar's, so Transcripts there refuses them whichever side pressed them, where h
    // below shares both columns and only asks the column the key is in.
    if (!deps.channelOnScreen() || !deps.channelInSight() || deps.threadListOnScreen()) return false;
    if (!deps.searchOpen()) deps.setSearchOpen(true);
    if (which === "pinned") deps.setPinnedOnly(!deps.pinnedOnly());
    else if (which === "author") deps.cycleAuthorFilter();
    else deps.setLinksOnly(!deps.linksOnly());
    deps.focusChannelList();
    return true;
  }

  /**
   * `#443 undo-key-general`. Every undo still on offer, newest first, each with the act its chip
   * performs — the chip's own click, word for word, so the key and the chip can never disagree about
   * what Undo does. An offer counts while its chip is up: a Done while `lastDismissal` stands, a
   * dismissed send while its copy is held, a removed bookmark in the channel it was removed in (its
   * chip is drawn nowhere else, and undoing another channel's removal from here would move a line
   * the reader is not looking at). Stamped as each was made (`nextUndoAt`); an offer a build from
   * before the stamps left standing has none, and counts oldest.
   */
  function liveUndos(): Array<() => void> {
    const held: Array<{ at: number; run: () => void }> = [];
    const done = deps.doneOffer();
    if (done !== null) {
      held.push({ at: done.at || 0, run: () => deps.undoDone() });
    }
    const sendOffer = deps.sendOffer();
    if (sendOffer && deps.sendHeld(sendOffer.id)) {
      held.push({ at: sendOffer.at || 0, run: () => {
        const offer = deps.sendOffer();
        if (offer) deps.putBackSend(offer.id);
      } });
    }
    const bookmarkOffer = deps.bookmarkOffer();
    if (bookmarkOffer && bookmarkOffer.channel === deps.currentChannelId()) {
      held.push({ at: bookmarkOffer.at || 0, run: () => deps.undoBookmarkRemoval() });
    }
    return held.sort((a, b) => b.at - a.at).map(({ run }) => run);
  }

  return {
    voiceFromKeyboard,
    viewFromKeyboard,
    docsFromKeyboard,
    transcriptsFromKeyboard,
    readModeFromKeyboard() {
      if (!deps.channelOnScreen() || !deps.channelInSight() || deps.readModeHidden()) return false;
      deps.cycleReadMode();
      deps.setStatus(deps.readModeSaid());
      return true;
    },
    filterFromKeyboard,
    undoFromKeyboard() {
      if (!deps.channelOnScreen()) return false;
      const [newest] = liveUndos();
      if (!newest) deps.setStatus("Nothing to undo.");
      else newest();
      return true;
    },
  };
}
