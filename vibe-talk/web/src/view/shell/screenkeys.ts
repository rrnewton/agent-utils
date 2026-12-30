// The keys for the search, Settings, Help, Back and Escape (`#224 keyboard-shortcuts`, `#344 search-shortcut`,
// `#281 view-keys`, `#277 reply-in-column`; `#624 voice-page-modularity`, moved from the legacy script into
// view/shell for the plan's step 17): what "/", Ctrl+/, ",", "?" and Escape do on each screen, and where Back
// goes from the screen that is up. The screens, the search, the menus, the reply, the threads and the lists
// they act on are the page's.

import { childByClass, nodeWithin, shownNode } from "../dom/index.ts";
import type { Screens } from "./screens.ts";

/** Where the keys act in a list: its pane and the row, either of them possibly null. */
export interface KeyPlace<Pane> {
  readonly pane: Pane | null;
  readonly row: HTMLElement | null;
}

export interface ScreenKeysDependencies<Pane> {
  /** Which screen is up, the screen Help returns to, and setting where it returns. */
  readonly screens: Pick<Screens, "screen" | "beforeSettings" | "helpReturn" | "setHelpReturn" | "view">;
  /** Show the screen `name`. */
  showScreen(name: string, stands?: () => boolean): boolean;
  /** Leave Settings or Help, as their Back button does. */
  closeSettings(): void;
  /** Show the Help screen at its entry `entry`. */
  showHelp(entry: string): void;
  /** An element of the page by id. */
  byId(id: string): HTMLElement;
  /** Whether the search is open. */
  searchOpen(): boolean;
  /** Open or close the search. */
  setSearchOpen(open: boolean): void;
  /** Open the Go to message box (`#2927 goto-message`); whether it opened. `drafts`: it opened over the Drafts list. */
  openGotoMessage(drafts?: boolean): boolean;
  /** The names of the menus open over the page (a ⋯ menu, the pace popover, the prompts tray, ...). */
  openMenus(): Iterable<string>;
  /** Close the open menu `name`; whether it was open. */
  closeOpenMenu(name: string): boolean;
  /** Close the open ⋯ menu on Escape; whether there was one. */
  closeRowMenuOnEscape(event: unknown): boolean;
  /** Whether the reply's box is docked in a list. */
  replyDocked(): boolean;
  /** Whether the keys are in the column the reply is open in. */
  replyKeysHere(): boolean;
  /** Whether the keys are in the right column (`#277`): Escape acts there, not on the left. */
  inSide(): boolean;
  /** Put the reply down. */
  closeReply(): void;
  /** Whether the thread list covers the left column. */
  threadListOnScreen(): boolean;
  /** Back out of the thread list, to what it was chosen from. */
  threadListBack(): void;
  /** Whether the channel's view is on screen. */
  channelOnScreen(): boolean;
  /**
   * Whether a list the one search bar filters is in sight for the keys, by the layout
   * (`#3359`): on the main screen the channel in the column dispatch put the key in,
   * and off it — where the reader stands in no column — any list that will be in
   * sight when Settings or Help closes. Asking the thread list whether it was on a
   * screen Settings hadn't returned to yet covered neither.
   */
  searchInSight(): boolean;
  /** The view the channel's list shows ("thread" in a thread). */
  selectionView(): string;
  /** Whether the code works in the right column and that column shows the thread cards. */
  sideShowsCards(): boolean;
  /** Leave the thread on screen. */
  leaveThread(): void;
  /**
   * Whether Transcripts stands over the channel, and leaving it (`#3359`): Escape
   * takes the same top level Back does. Unwired, there is no Transcripts view.
   */
  transcriptsOpen?(): boolean;
  closeTranscripts?(): void;
  /** Whether a transcript day is open over the index, and its way back there (`#3359`). */
  transcriptDayOpen?(): boolean;
  closeTranscriptDay?(): void;
  /** The pane and row the keys act on from `target`. */
  keyContext(target: HTMLElement): KeyPlace<Pane>;
  /** Select `row` of `pane`; `bring` false leaves the scroll where it is. */
  selectRow(pane: Pane, row: HTMLElement, bring: boolean): void;
  /** Settle the focus after the search closes. */
  settleFocus(): void;
  /** Whether `node` is a message box. */
  isComposer(node: HTMLElement): boolean;
  /** Give the focus to the list of `pane`. */
  focusList(pane: Pane | null): void;
  /** The list's pane `node` is in, or null. */
  paneFor(node: HTMLElement): Pane | null;
  /** Forget a channel being picked by its keys. */
  forgetChannelPick(): void;
  /** Put out a highlighted thread card on screen; whether there was one (`#277 thread-card-focus`). */
  putOutLitCard(): boolean;
  /** Let go of a thread selected in All by its strip; whether there was one (`#299 all-thread-strip`). */
  clearAllThreadFocus(): boolean;
  /** Put out the linked message's mark where it is on screen; whether it was (`#890 voice-page-linked-highlight`). */
  clearLinkedMark(): boolean;
}

/** The keys. Each returns whether it did anything, as a binding of the keymap does. */
export interface ScreenKeys {
  /**
   * "/": the search, with its field ready to type in. It was Ctrl+S (Cmd+S) as well until `#248
   * composer-key` gave that chord to the message box; the glass over the list is the other way in, and
   * Ctrl+/ (Cmd+/) the way in wherever the channel's bar can show (`searchFromAnywhere`).
   * Settings and Help are left first, as their Back button leaves them, where the guards let the
   * search through to the main screen behind them: the search is over the list they cover.
   * On Welcome and sign-in themselves, in Documents — where the stylesheet
   * hides the channel's bar — and over a list that isn't in sight, there is nothing this bar may
   * search, and nothing happens (`#3359`). Pressed again while the search is
   * open, the field takes the focus back with its text selected, ready to be typed over.
   */
  searchFromKeyboard(): boolean;
  /**
   * Ctrl+/ (Cmd+/): the search wherever the channel's bar can show, whatever holds the focus there.
   * `#344 search-shortcut`, narrowed by `#3359`. The owner:
   * "want reliable cmd-/ for search ... Sometimes just pressing '/' doesn't work". A bare "/" is a character
   * in a field, the type-to-find of a picker, a step of a slider, and nothing with single keys off, so
   * after a send (the focus stays in the box) or a channel chosen with the mouse (it stays on the picker)
   * it searched nothing. The chord has none of those focus exceptions; its screen and view
   * refusals are `searchFromKeyboard`'s above.
   *
   * An open ⋯ menu, the pace popover or the prompts tray closes first, as the back gesture closes them, so
   * the back stack stays in step (`#304 back-gesture-in-app`) — once the guards have let it through, since a
   * press the guards refuse shouldn't put Recently dismissed's pop-out down on its way to nothing
   * (`#3359`). The mode popup is the one menu a refused chord still loses, and it isn't the search's
   * doing: the selector's own listener dismisses its list on any Ctrl or Cmd chord, so no chord
   * leaves it standing. A reply open in a list stays open: the
   * search is over the list it is in. So does a message's details sheet, which is part of its row, not
   * something over the list. Then it is "/" (`searchFromKeyboard`). True wherever dispatch reaches it,
   * on sign-in too, where there is nothing to search. Dispatch itself stands down under the full-screen
   * glossary and while an input method composes, before it swallows anything, so the browser keeps
   * the chord there.
   */
  searchFromAnywhere(): boolean;
  /**
   * Ctrl+Cmd+M (Ctrl+Alt+M off a Mac): the Go to message box, from anywhere the main screen
   * is up or waits behind Settings or Help (`#2927 goto-message`, `#3359`). As the search's
   * chord: open menus close first once the screen has let it through, Settings and Help are
   * left as their Back leaves them, and the chord is taken wherever dispatch reaches it, on
   * Welcome and sign-in too, where there is nothing to jump to and this
   * chord closes no menu for it (`#3359`). Documents keeps the box, which shows there
   * where the channel's search bar doesn't. A reply open in a list stays
   * open; the box is over the list it is in, and the jump keeps its Back
   * level.
   */
  gotoMessageFromKeyboard(): boolean;
  /**
   * "," and Ctrl+, (Cmd+,): Settings, from the screens the gear is on (the main one and sign-in), and
   * back out of Settings or Help to where the reader was, as Back takes them. Every control in Settings
   * keeps its value the moment it changes, so leaving is all that "save and exit" needs.
   */
  settingsFromKeyboard(): boolean;
  /**
   * Leave Help: back to Settings, or to wherever `?` was pressed
   * (`helpReturn`). `stands` is Back's act capture where Back is the
   * caller (`#3469`); Help's own Back and Escape hand none, and a
   * Settings opening captures for itself then.
   */
  closeHelp(stands?: () => boolean): void;
  /**
   * "?" and Ctrl+? (Cmd+?, which is Cmd+Shift+/): the list of every key, the Keyboard entry of the Help
   * screen, and Escape back to where it was pressed with the place of the reader kept. From the screens
   * the gear reaches. Ctrl+/ (Cmd+/) was this until `#344 search-shortcut` gave it to the search.
   */
  keysFromKeyboard(): boolean;
  /**
   * Whether the reply's box is on screen: open in a list of the main screen (`#410 inline-reply-editor`).
   * c and Ctrl+S write in it, and Back puts it down — before it leaves a thread.
   */
  replyOnScreen(): boolean;
  /**
   * Where Back goes from the screen that is up, taken; false when there is no Back to take. The thread
   * list's is what it was chosen from (`threadListBack`, `#281 view-keys`): it covers the left column,
   * so a thread there is not on screen to leave.
   *
   * `#277 reply-in-column`. A reply open in a column is that column's Back, not the other's: Escape on
   * the other column's list does there what it does with no reply open, and leaves the reply, out of
   * sight of the keys, as it is. Escape runs in the column of the keys (`paneColumn`).
   */
  goBack(): boolean;
  /**
   * What Escape does: the first that applies of the proposal's section 5.2. An open ⋯ menu, the pace
   * popover, the prompts tray, or a details sheet closes; then the search; then a message box with text
   * in it is left, the draft kept and the focus back on the list (question 4), while an empty one goes
   * Back at once, there being nothing to keep; a picker on the bar is left for the list, whatever it
   * holds (`isBarPicker`); then a highlighted thread card of the keys' own column is put out (`#277
   * thread-card-focus`); then a thread selected in All by its strip is let go, in All's column (`#299
   * all-thread-strip`); then the linked message's mark in that column is put out (`#890
   * voice-page-linked-highlight`); then Back: out of Settings, Help or Reply, out of the thread list to what it
   * was chosen from, or out of a thread — to the thread list, for one opened from it (`#281 view-keys`).
   * With none of those it does nothing: in particular it marks nothing read, which is the proposal's
   * answer to the clients whose Escape does.
   */
  onEscape(event: unknown, target: HTMLElement): boolean;
}

export function createScreenKeys<Pane>(deps: ScreenKeysDependencies<Pane>): ScreenKeys {
  const screens = deps.screens;

  /** Whether Settings or Help covers whatever the reader was on. */
  function covering(): boolean {
    return screens.screen() === "settings" || screens.screen() === "help";
  }

  /**
   * Whether the main screen is up, or waits behind Settings or Help — the
   * whole screen predicate the view chords carry (`#3359`). The covering
   * half alone wasn't it: Welcome and sign-in themselves passed, so a chord
   * there closed the menus that had survived inside the main screen and
   * only then found no main screen to act on.
   */
  function mainReachable(): boolean {
    return screens.screen() === "main" || (covering() && screens.beforeSettings() === "main");
  }

  /**
   * Whether any guard refuses the search, decided before anything closes
   * (`#3359`). Ctrl+/ used to put every menu down and only then ask, so a
   * refused press still took Recently dismissed's pop-out with it — over
   * sign-in, and over a covered list or Transcripts alone just the same.
   * This holds all four answers now: the screen, the return behind a
   * covering one, the view, and the sight of a list. The chord asks once
   * and doesn't ask again after the menus close, since giving the focus
   * back to a menu's button isn't a new layout for it to judge.
   */
  function searchRefused(): boolean {
    // Settings or Help over sign-in goes back to sign-in, whatever list the
    // layout names behind it, and Welcome and sign-in have no main screen
    // under them to return to at all.
    if (!mainReachable()) return true;
    // Documents is the third view, and the stylesheet hides the floating
    // bar there because the glass is the channel's. Ctrl+/ in the reader
    // therefore lost the outline to a search nobody could see, and a bare
    // / opened that hidden bar without the menus. Settings and Help over
    // Documents belong here too, since the view doesn't change under them.
    // Refusing the channel's bar is only the floor: where the chord ought
    // to go in a view with a search field of its own is #3362
    // documents-search-chord's decision.
    if (screens.view() === "docs") return true;
    // One bar filters both columns, so / from the right thread beside Transcripts
    // searches what the reader can see there, while / from Transcripts itself does nothing.
    // Asked before Settings is left, since a chord that finds no visible list shouldn't close
    // Settings on its way to nothing — and off the main screen any list that will be in
    // sight on return counts, so a plain list and a right thread both answer. The call's
    // view keeps its own search, as before.
    return screens.view() === "discord" && !deps.searchInSight();
  }

  /** The search itself, for a press `searchRefused` has already let through. */
  function openSearch(): boolean {
    if (covering()) deps.closeSettings();
    if (!deps.searchOpen()) deps.setSearchOpen(true);
    const field = deps.byId("search-field") as HTMLInputElement;
    field.focus();
    if (typeof field.select === "function") field.select();
    return true;
  }

  function searchFromKeyboard(): boolean {
    return !searchRefused() && openSearch();
  }

  function closeHelp(stands?: () => boolean): void {
    deps.showScreen(screens.helpReturn(), stands);
  }

  function replyOnScreen(): boolean {
    return deps.replyDocked() && screens.screen() === "main";
  }

  function goBack(): boolean {
    if (screens.screen() === "settings") deps.closeSettings();
    else if (screens.screen() === "help") closeHelp();
    // `#3359`: Transcripts stands over the channel's thread, list and reply alike,
    // so in the left column it goes first — Escape must never close a thread the
    // reader can't see — and an open day goes back to the index before the view
    // itself goes. It lives in the left pane, though, so while two columns are
    // up Escape in the right one keeps doing that column's Back (`#277`). The
    // thread list is the other way round: Transcripts covers it whole, so the
    // view on screen is the one Escape takes, whichever column held the keys.
    // The browser's Back, which has no column, takes Transcripts from anywhere
    // (`navigation.ts`).
    else if (screens.screen() === "main" && deps.transcriptsOpen?.()
      && (!deps.inSide() || deps.threadListOnScreen())) {
      if (deps.transcriptDayOpen?.()) deps.closeTranscriptDay?.();
      else deps.closeTranscripts?.();
      deps.settleFocus();
    } else if (replyOnScreen() && deps.replyKeysHere()) deps.closeReply();
    else if (deps.threadListOnScreen()) deps.threadListBack();
    // Not over the right column's cards, whose column still holds the thread it showed last: that Back
    // was the X with nothing to close, and put the cards back at their foot. `#277 thread-card-focus`.
    else if (deps.channelOnScreen() && deps.selectionView() === "thread" && !deps.sideShowsCards()) deps.leaveThread();
    else return false;
    return true;
  }

  /** Close the details sheet on the message the keys act on. Returns whether one was open. */
  function closeDetailsOn(target: HTMLElement): boolean {
    const { pane, row } = deps.keyContext(target);
    const sheet = row ? childByClass(row, "msg-details") : null;
    if (!pane || !row || !sheet) return false;
    const inside = nodeWithin(sheet, document.activeElement);
    row.removeChild(sheet);
    if (inside) deps.selectRow(pane, row, false);
    return true;
  }

  /**
   * A picker on the bar of the main screen: the channel's, or the thread's. Every single key on one is
   * its own (`keepsOwnKeys`), so Escape is the way off it, back to the list, as from a message box
   * with text in it: the first Escape leaves the picker and the next goes Back.
   */
  function isBarPicker(node: HTMLElement | null | undefined): boolean {
    return screens.screen() === "main" && Boolean(node) && ["discord-channel", "thread-select"].includes(String((node as HTMLElement).id || ""));
  }

  return {
    searchFromKeyboard,
    searchFromAnywhere() {
      // The guards first (`#3359`): this code closes no menu for a chord
      // that won't search, and dispatch has still taken the chord, so the
      // browser doesn't get it here. The mode popup goes anyway, because the selector
      // dismisses its own list on any Ctrl or Cmd chord — its rule, and a
      // chord must never leave an open list standing over what it did.
      if (searchRefused()) return true;
      for (const name of deps.openMenus()) deps.closeOpenMenu(name);
      openSearch();
      return true;
    },
    gotoMessageFromKeyboard() {
      // Every menu but the box itself: pressed again while it is open, the
      // box keeps its text and takes the focus back, as the search does.
      // `#2884`: over the Drafts list, the jump's Back reopens it.
      // The search's screen check (`#3359`), before any menu closes, but
      // not its view one: Settings or Help over sign-in stays standing,
      // Welcome and sign-in keep the menus that survived inside the main
      // screen, and Documents still gets the box, which shows there.
      if (!mainReachable()) return true;
      const covers = covering();
      const drafts = [...deps.openMenus()].includes("menu:drafts");
      for (const name of deps.openMenus()) if (name !== "menu:goto") deps.closeOpenMenu(name);
      if (covers) deps.closeSettings();
      deps.openGotoMessage(drafts);
      return true;
    },
    settingsFromKeyboard() {
      if (screens.screen() === "settings" || screens.screen() === "help") {
        deps.closeSettings();
        return true;
      }
      if (screens.screen() === "main" || screens.screen() === "signin") {
        deps.showScreen("settings");
        return true;
      }
      return false;
    },
    closeHelp,
    keysFromKeyboard() {
      if (screens.screen() !== "help") {
        if (!["main", "signin", "settings"].includes(screens.screen())) return false;
        screens.setHelpReturn(screens.screen());
      }
      deps.showHelp("keyboard");
      return true;
    },
    replyOnScreen,
    goBack,
    onEscape(event, target) {
      if (deps.closeRowMenuOnEscape(event)) return true;
      // `#2927 goto-message`. The Go to message box, over everything it opened over.
      if (deps.closeOpenMenu("menu:goto")) return true;
      // `#1038 documents-outline-popup`. The document outline, before the rest.
      if (deps.closeOpenMenu("menu:outline")) return true;
      // `#3359 vibe-talk-mode-popup`. The mode list, choosing nothing.
      if (deps.closeOpenMenu("menu:mode")) return true;
      // The pace popover and the prompts tray, as the back gesture closes them (`#304 back-gesture-in-app`).
      if (deps.closeOpenMenu("menu:pace") || deps.closeOpenMenu("menu:prompts") || deps.closeOpenMenu("menu:actions")) return true;
      // `#348 settings-dynamic-lists`. The pop-out over Recently dismissed, before Settings itself.
      if (deps.closeOpenMenu("menu:dismissed")) return true;
      if (closeDetailsOn(target)) return true;
      if (deps.searchOpen() && screens.screen() === "main") {
        deps.setSearchOpen(false);
        deps.settleFocus();
        return true;
      }
      if (deps.isComposer(target) && shownNode(target)) {
        if (String((target as HTMLInputElement).value || "") === "" && goBack()) return true;
        deps.focusList(deps.paneFor(target));
        return true;
      }
      if (isBarPicker(target)) {
        deps.forgetChannelPick();
        deps.focusList(deps.paneFor(target));
        return true;
      }
      if (deps.putOutLitCard()) return true;
      // `#299 all-thread-strip`. A thread selected in All by its strip is let go before All is left.
      if (deps.clearAllThreadFocus()) return true;
      // `#890 voice-page-linked-highlight`. The linked message's mark, the last thing on screen before Back.
      if (deps.clearLinkedMark()) return true;
      return goBack();
    },
  };
}
