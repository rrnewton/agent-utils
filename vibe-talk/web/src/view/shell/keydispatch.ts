// The page's keyboard dispatch (`#224 keyboard-shortcuts`, `#344 search-shortcut`, `#403 composer-key-global`;
// `#624 voice-page-modularity`, moved from the legacy script into view/shell for the plan's step 17): the two
// keydown listeners that walk the keymap, which binding a key runs, whether a chord may fire where the focus is,
// the Ctrl keys a text field keeps on a Mac, and the column it runs in. The keymap itself, what each binding
// does, and registering the listeners are the page's.

import { MAC_FIELD_EDIT_LETTERS, appleKeyboard, chordMatches, swallow, typesCharacter } from "./chords.ts";
import type { KeyChord, KeyEvent } from "./chords.ts";

/** A keydown, as the dispatch reads it. */
export interface DispatchedKey extends KeyEvent {
  readonly isComposing?: boolean;
  readonly keyCode?: number;
  readonly repeat?: boolean;
  readonly defaultPrevented?: boolean;
  readonly target?: unknown;
}

/** A binding of the keymap, as far as the dispatch reads it. */
export interface KeyBinding<Target> {
  readonly chords: readonly KeyChord[];
  /** What the key does; true when it took the key. A binding without one is only listed. */
  readonly run?: (event: DispatchedKey, target: Target) => unknown;
  /** Heard first, at the window, whatever holds the focus (its chords with Ctrl or Cmd). */
  readonly everywhere?: boolean;
  /** Fires in a text field too. */
  readonly inField?: boolean;
  /** A held key repeats it. */
  readonly repeats?: boolean;
  /** The group of the list of keys it is in. */
  readonly group?: string;
}

export interface KeyDispatchDependencies<Target, Pane, Column> {
  /** The keymap, walked in order. */
  keymap(): readonly KeyBinding<Target>[];
  /** Whether the single-key shortcuts are on. */
  singleKeysOn(): boolean;
  /** Whether `target` is a field that types. */
  isTextField(target: Target): boolean;
  /** Whether `target` answers its own keys (a slider, a menu). */
  keepsOwnKeys(target: Target): boolean;
  /** The keys are in use: the one selection moves from wherever the mouse put it. */
  keysInUse(): void;
  /** The name of the reader's Ctrl or Cmd key: "Cmd" on an Apple keyboard. */
  modKeyName(): string;
  /** The element holding the focus, for a key with no target. */
  activeElement(): Target;
  /**
   * The pane a key on `target` is for (`paneFor`, `#3359`): the column it stands in, else
   * the one used last that the keys can reach, judged by the layout rather than the
   * screen, so a key under Settings already knows which column closing it will show.
   */
  paneFor(target: Target): Pane | null;
  /** The column of `pane`. */
  paneColumn(pane: Pane): Column;
  /** The column the keys moved last. */
  mainColumn(): Column;
  /** Run `act` in `column`. */
  inColumn(column: Column, act: () => void): void;
  /** The groups whose keys are the reader acting in the list: moving through the messages, acting on one. */
  readonly listGroups: readonly string[];
  /** The reader acted in the list. */
  readerActed(): void;
  /** A key no binding took: the scroll keys'. */
  routeScrollKey(event: DispatchedKey, target: Target): void;
  /**
   * `#2233 vibe-talk-glossary-popup`. Whether a full-screen popup covers the page: then no key of the
   * page acts, chords heard everywhere included, since what they act on is under the popup, and the
   * popup answers its own keys (Escape, Tab). Both listeners return before taking anything, so a
   * chord the page would otherwise swallow — Ctrl+S's Save page, Ctrl+/'s default — stays the
   * browser's there. Unwired, nothing covers the page.
   */
  pageCovered?(): boolean;
}

/** The two listeners and the rule they share. */
export interface KeyDispatch<Target> {
  /** The keydown listener at the document: every key but the few `onEverywhereKey` takes first. */
  onPageKey(event: DispatchedKey | null | undefined): void;
  /**
   * The chords that act whatever holds the focus: those of the six bindings marked `everywhere` —
   * Ctrl+[ and Ctrl+] for the places, the search's Ctrl+/ (`#344 search-shortcut`), Go to message,
   * Ctrl+g, Ctrl+8, and the message box's Ctrl+S (`#403 composer-key-global`), Cmd for Ctrl where
   * the keymap says so.
   *
   * Registered at the WINDOW in the CAPTURE phase, which a keydown reaches first: before the document,
   * before any element's own listener and before `onPageKey`. So nothing the page adds later can keep the
   * chord from it, a listener that stops the key included. Only a window capture listener registered
   * before it could, and the page has none; a browser extension's is out of the page's reach. Where
   * dispatch hears the chord its default is refused at once, even where it finds nothing to open; a held
   * chord's repeats are refused too, and do nothing more. It doesn't hear one at all while an input
   * method composes or the full-screen glossary covers the page, though: those returns come first, so
   * the browser keeps Ctrl+S and Ctrl+/ there. The key is NOT stopped: `onPageKey` still hears
   * it, notes the keys in use, and leaves it alone as a key already taken (`defaultPrevented`).
   *
   * Nothing fires while an input method composes. An AltGr chord (Ctrl and Alt together, as Windows sends
   * it) matches no binding but Go to message's Ctrl+Alt+M (`#2927 goto-message`, whose AltGr
   * trade is the owner's chord off a Mac), so a "/" typed with AltGr is still a "/".
   */
  onEverywhereKey(event: DispatchedKey | null | undefined): void;
  /** Whether `chord` of `binding` may fire with the focus on `target`. */
  chordAllowed(binding: KeyBinding<Target>, chord: KeyChord, target: Target): boolean;
  /**
   * Whether `event` is one of the keys that edit text in every field on a Mac, pressed in a text field on an
   * Apple keyboard: Ctrl and one of `MAC_FIELD_EDIT_LETTERS`, without Cmd. Such a key is the field's, never
   * a chord of the page, so in a message box on a Mac Ctrl+K deletes to the end of the line as it does
   * everywhere else there, and Cmd+K is the channel picker. Off the field, and on other keyboards, Ctrl
   * works as Cmd does. Ctrl+S is not one of them, so a Mac field doesn't keep it from a message
   * box that waits.
   */
  macFieldEditKey(event: DispatchedKey, target: Target): boolean;
}

export function createKeyDispatch<Target, Pane, Column>(deps: KeyDispatchDependencies<Target, Pane, Column>): KeyDispatch<Target> {
  function chordAllowed(binding: KeyBinding<Target>, chord: KeyChord, target: Target): boolean {
    if (typesCharacter(chord) && !deps.singleKeysOn()) return false;
    if (chord.mod || chord.key === "Escape" || binding.inField) return true;
    return !deps.isTextField(target) && !deps.keepsOwnKeys(target);
  }

  function macFieldEditKey(event: DispatchedKey, target: Target): boolean {
    if (!event.ctrlKey || event.metaKey || !deps.isTextField(target) || !appleKeyboard(deps.modKeyName())) return false;
    const key = String(event.key || "");
    const letter = /^[a-z]$/i.test(key) ? key.toLowerCase() : /^Key[A-Z]$/.test(String(event.code || ""))
      ? String(event.code).slice(3).toLowerCase() : "";
    return letter !== "" && MAC_FIELD_EDIT_LETTERS.includes(letter);
  }

  /** The key's target, else the focus. */
  const targetOf = (event: DispatchedKey): Target => (event.target || deps.activeElement()) as Target;

  /**
   * `#229 desktop-two-column`. In the column of the list the key is for: the one the focus
   * is in, else the one the reader used last that the keys can reach. The one dispatch
   * every key goes through, off the main screen too (`#3359`): Settings used to drop the
   * question and run in the left column, so Ctrl+/ over a plain thread list asked the
   * covered left channel whether anything was in sight, heard no, and stayed in Settings
   * — and over a right thread beside Transcripts it asked Transcripts the same. Acts that
   * are the page's or the left bar's already come back to the left column themselves, and
   * the rest ask the screen, so knowing the column under Settings changes only the keys
   * that were judging the wrong one.
   */
  function inColumnOf(target: Target, act: () => void): void {
    const pane = deps.paneFor(target);
    deps.inColumn(pane ? deps.paneColumn(pane) : deps.mainColumn(), act);
  }

  /** `onPageKey`, in the column it chose: the first binding that takes the key, else the scroll keys. */
  function dispatchKey(event: DispatchedKey, target: Target): void {
    for (const binding of deps.keymap()) {
      if (!binding.run) continue;
      if (!binding.chords.some((chord) => chordMatches(chord, event) && chordAllowed(binding, chord, target))) continue;
      // A held key repeats only the keys that move: a held e is one Done, not a Done on every row it passes.
      if (event.repeat && !binding.repeats) continue;
      // A key that moves through the messages or acts on one is the reader acting in the list, measured
      // from where they are (`readerActed`). The keys for a filter, the search and Escape are not: they
      // ARE filter changes, and a filter turned on and off again by them is a round trip. `#243`.
      if (binding.group !== undefined && deps.listGroups.includes(binding.group)) deps.readerActed();
      if (binding.run(event, target)) {
        swallow(event);
        return;
      }
    }
    deps.routeScrollKey(event, target);
  }

  return {
    chordAllowed,
    macFieldEditKey,
    onPageKey(event) {
      if (!event || event.isComposing || event.keyCode === 229) return;
      if (deps.pageCovered?.()) return;
      // `#239 single-selection`. A key moves the one selection from wherever the mouse put it. Said
      // before a key its own element took (Escape out of the search, Enter in a message box) is left
      // alone: the keys are in use all the same, and what a still pointer lights stays put away.
      deps.keysInUse();
      if (event.defaultPrevented) return;
      const target = targetOf(event);
      if (macFieldEditKey(event, target)) return;
      inColumnOf(target, () => dispatchKey(event, target));
    },
    onEverywhereKey(event) {
      if (!event || event.isComposing || event.keyCode === 229) return;
      if (deps.pageCovered?.()) return;
      const binding = deps.keymap().find((one) => one.everywhere && one.run &&
        one.chords.some((chord) => chord.mod && chordMatches(chord, event)));
      if (!binding) return;
      swallow(event);
      if (event.repeat) return;
      deps.keysInUse();
      const target = targetOf(event);
      inColumnOf(target, () => binding.run?.(event, target));
    },
  };
}
