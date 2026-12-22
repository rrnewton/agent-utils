// Saying the keys (`#224 keyboard-shortcuts`, `#295 key-hints`, `#281 view-keys`; `#624 voice-page-modularity`,
// moved from the legacy script into view/shell for the plan's step 17): every place a reader looks for the keys,
// said from the keymap in the words on their own keyboard. The keymap itself, and when the keys are said again,
// are the page's.

import { appleKeyboard, typesCharacter } from "./chords.ts";
import type { KeyChord } from "./chords.ts";
import type { RowShortcuts } from "./rowshortcuts.ts";

/** A binding of the keymap, as far as saying it reads it. */
export interface SaidBinding {
  /** Which part of the list of keys it is in. */
  readonly group?: string;
  readonly chords: readonly KeyChord[];
  /** What it does, as the list of keys says it: asked each time the list is drawn where it names a chord. */
  readonly does: string | (() => string);
  /** Ids of the buttons of the page this key presses, for `aria-keyshortcuts`. */
  readonly controls?: readonly string[];
  /** Classes of the buttons of a row this key presses, the same. */
  readonly rowControls?: readonly string[];
  /** The view this key chooses, where one button per view stands for it (`viewChoice` of the keymap). */
  readonly viewChoice?: string;
}

/** The names this list gives the named keys. */
export const KEY_WORDS: Readonly<Record<string, string>> = {
  Escape: "Esc", " ": "Space", PageUp: "PgUp", PageDown: "PgDn", ArrowDown: "↓", ArrowUp: "↑",
  ArrowLeft: "←", ArrowRight: "→",
};

/**
 * The names the hover hint gives punctuation keys (`#2107` design review, R8): in a hint standing
 * alone, ", or Ctrl+," reads as punctuation, not as a key. The list of keys keeps the glyphs,
 * where each row's meaning beside them says what they are.
 */
export const HINT_KEY_WORDS: Readonly<Record<string, string>> = {
  ...KEY_WORDS, ",": "Comma", "/": "Slash", ".": "Period", ";": "Semicolon", ":": "Colon",
  "^": "Caret", "\\": "Backslash",
};

/**
 * One chord, in the words on the keyboard of the reader: "Ctrl+S" or "Cmd+S", "Option+↓", "Shift+E", "j".
 * `mod` is the name of the reader's Ctrl or Cmd key; a keyboard that says Cmd says Option for Alt.
 */
export function chordWords(chord: KeyChord, mod: string, words: Readonly<Record<string, string>> = KEY_WORDS): string {
  const parts: string[] = [];
  // `#2927 goto-message`: Ctrl+Cmd on a Mac; off one, the way in is Ctrl+Alt.
  if (chord.ctrlMeta) parts.push(appleKeyboard(mod) ? "Ctrl+Cmd" : "Ctrl+Alt");
  else if (chord.mod) parts.push(mod);
  if (chord.alt) parts.push(appleKeyboard(mod) ? "Option" : "Alt");
  if (chord.shift) parts.push("Shift");
  const letter = /^[a-z]$/.test(chord.key);
  parts.push(words[chord.key] || (letter && (chord.shift || chord.mod) ? chord.key.toUpperCase() : chord.key));
  return parts.join("+");
}

/** One chord as `aria-keyshortcuts` names it: "Control+S Meta+S" for a chord, as either key works. */
export function chordShortcuts(chord: KeyChord): string[] {
  // `#2927 goto-message`: both spellings of the chord, as both work.
  if (chord.ctrlMeta) {
    const key = /^[a-z]$/.test(chord.key) ? chord.key.toUpperCase() : chord.key;
    return [`Control+Meta+${key}`, `Control+Alt+${key}`];
  }
  const tail: string[] = [];
  if (chord.alt) tail.push("Alt");
  if (chord.shift) tail.push("Shift");
  tail.push(chord.key === " " ? "Space" : /^[a-z]$/.test(chord.key) ? chord.key.toUpperCase() : chord.key);
  const said = tail.join("+");
  return chord.mod ? [`Control+${said}`, `Meta+${said}`] : [said];
}

/**
 * What the list of keys says under the views: where their chords work, what became of the bare digits,
 * and where a browser may keep the chords for itself. `#281 view-keys`. Chromium hands a page Ctrl+1 to
 * Ctrl+8 (Cmd on a Mac) before it switches tabs with them — they are not among the shortcuts it
 * reserves — and in the installed app there are no tabs to switch; another browser may keep them.
 */
export function viewKeysNote(mod: string): string {
  return `${mod}+0 goes to the voice view, and ${mod}+1 to ${mod}+4 work from anywhere, in a message box or the search too, and type nothing there. ` +
    `${mod}+5 and ${mod}+9 go to Documents, and ${mod}+7 goes to Transcripts. ` +
    "1, 2 and 3 on their own no longer change the view. In a browser tab, Chrome and Edge let this page have " +
    `${mod}+1 to ${mod}+4 before their own tab switching; a browser that keeps them for its tabs switches tabs ` +
    "instead, and the view picker in the bar chooses the same four views.";
}

export interface KeyHintsDependencies {
  /** The keymap, in the order the list of keys says it. */
  keymap(): readonly SaidBinding[];
  /** Whether the single-key shortcuts are on. */
  singleKeysOn(): boolean;
  /** The name of the reader's Ctrl or Cmd key. */
  modKeyName(): string;
  /** Whether a bare Enter sends: the reader's "Enter to send", as the box handler reads it. */
  enterSends(): boolean;
  /** The Send buttons' ids (`SEND_KEYS`), whose shortcut is their box's Enter. */
  readonly sendButtonIds: readonly string[];
  /** The new-line keys' ids (`NEWLINE_KEYS`), whose shortcut is the box's other Enter. */
  readonly newlineButtonIds: readonly string[];
  /** An element of the page by id. */
  byId(id: string): HTMLElement;
  /** Where the row buttons' shortcuts are kept for the rows drawn later. */
  readonly rowShortcuts: RowShortcuts;
  /** The child of `row` with `className`, or null. */
  childByClass(row: HTMLElement, className: string): HTMLElement | null;
  /** The groups of the list of keys, in order. */
  readonly groups: readonly string[];
  /** The group of the view keys, said with `viewKeysNote` under it. */
  readonly viewGroup: string;
}

/** The keys, said. */
export interface KeyHints {
  /** The chords of a binding, said: "↓ or j", "1, 2, 3". `live` leaves out what the switch has turned off. */
  bindingWords(binding: SaidBinding, live?: boolean): string;
  /**
   * The live words for the page control `id`, in the reader's own modifier words: every binding that
   * names it, its live chords said, joined ", ". Empty where no live key presses it. The hover
   * tooltip reads these at show time, so a hint is the registry as it stands (`#2107`).
   */
  controlWords(id: string): string;
  /** The same, for a row button of class `className`. */
  rowWords(className: string): string;
  /** The same, for the view `viewChoice` names: its picker's row and the mode popup's row. */
  viewWords(viewChoice: string): string;
  /**
   * The words for a Send or new-line button `id`, from the same `enterSends` reading the box handler
   * decides a send by: a Send is "Enter" while Enter sends and `${mod}+Enter` while it does not, and
   * a new-line key the other Enter. Null where `id` is neither.
   */
  sendWords(id: string): string | null;
  /**
   * Say the keys where a reader looks for them, from the keymap and in the words on their own keyboard:
   * the list of every key on the Keyboard entry of the Help screen; the switch in Settings and the line
   * under it; and the `aria-keyshortcuts` of each button, which is what a screen reader reads, on the
   * page and on every row. Hover hints are the tooltip's, computed from the same registry at show time.
   */
  render(): void;
}

export function createKeyHints(deps: KeyHintsDependencies): KeyHints {
  const live = (chord: KeyChord): boolean => deps.singleKeysOn() || !typesCharacter(chord);

  function bindingWords(binding: SaidBinding, onlyLive = false, hint = false): string {
    const mod = deps.modKeyName();
    // Said once where two chords share the reader's words (`#2927
    // goto-message`: off a Mac both its chords are Ctrl+Alt+M).
    const words = [...new Set(binding.chords.filter((chord) => !onlyLive || live(chord))
      .map((chord) => chordWords(chord, mod, hint ? HINT_KEY_WORDS : KEY_WORDS)))];
    return words.length === 2 ? words.join(" or ") : words.join(", ");
  }

  /** For each control a key presses, the keys that press it now: id (or the class of a row button) to the attribute value. */
  function controlShortcuts(field: "controls" | "rowControls"): Map<string, string[]> {
    const out = new Map<string, string[]>();
    for (const binding of deps.keymap()) {
      for (const name of binding[field] || []) {
        const said = binding.chords.filter(live).flatMap(chordShortcuts);
        out.set(name, [...new Set([...(out.get(name) || []), ...said])]);
      }
    }
    return out;
  }

  /** The live words of every binding `pick` takes, said in the reader's modifier words and joined ", ". */
  function wordsOf(pick: (binding: SaidBinding) => boolean): string {
    return deps.keymap().filter(pick).map((binding) => bindingWords(binding, true, true)).filter((words) => words !== "").join(", ");
  }

  function controlWords(id: string): string {
    return wordsOf((binding) => (binding.controls || []).includes(id));
  }

  function rowWords(className: string): string {
    return wordsOf((binding) => (binding.rowControls || []).includes(className));
  }

  function viewWords(viewChoice: string): string {
    return wordsOf((binding) => binding.viewChoice === viewChoice);
  }

  function sendWords(id: string): string | null {
    const sends = deps.enterSends();
    if (deps.sendButtonIds.includes(id)) return sends ? "Enter" : `${deps.modKeyName()}+Enter`;
    if (deps.newlineButtonIds.includes(id)) return sends ? "Shift+Enter" : "Enter";
    return null;
  }

  function render(): void {
    const el = deps.byId;
    const mod = deps.modKeyName();
    const single = deps.singleKeysOn();
    (el("single-keys") as HTMLInputElement).checked = single;
    el("single-keys-hint").textContent = single
      ? "Keys such as j, k, e and / act on the messages. Press ? for the list."
      : `Off: Esc, the arrows, Enter and the ${mod} chords still work. ${mod}+? lists them.`;
    for (const [id, said] of controlShortcuts("controls")) {
      if (said.length) el(id).setAttribute("aria-keyshortcuts", said.join(" "));
      else el(id).removeAttribute("aria-keyshortcuts");
    }
    deps.rowShortcuts.set(controlShortcuts("rowControls"));
    for (const list of ["discord-log", "pinned-log"]) {
      for (const row of [...el(list).children] as HTMLElement[]) {
        for (const className of deps.rowShortcuts.classes()) {
          const button = deps.childByClass(row, className);
          if (button) deps.rowShortcuts.say(button, className);
        }
      }
    }
    // The Send and new-line buttons' keys, said as `aria-keyshortcuts` from the same `enterSends`
    // reading their hover words come from: a Send is Enter while Enter sends and the chord while it
    // does not, and a new-line key the other Enter (`#2107`). Titles stay their owners' — the hover
    // tooltip adds the words at show time, so no title here can drift from the registry.
    const sends = deps.enterSends();
    for (const id of deps.sendButtonIds) {
      el(id).setAttribute("aria-keyshortcuts", sends ? "Enter" : "Control+Enter Meta+Enter");
    }
    for (const id of deps.newlineButtonIds) {
      el(id).setAttribute("aria-keyshortcuts", sends ? "Shift+Enter" : "Enter");
    }
    const groups: HTMLElement[] = [];
    if (!single) {
      const off = document.createElement("p");
      off.className = "hint";
      off.textContent = `Single-key shortcuts are off in Settings: only Esc, the arrows, Enter, PgUp, PgDn, Home, End ` +
        `and the ${mod} and ${appleKeyboard(mod) ? "Option" : "Alt"} chords act.`;
      groups.push(off);
    }
    for (const group of deps.groups) {
      const heading = document.createElement("h3");
      heading.className = "key-group";
      heading.textContent = group;
      const list = document.createElement("ul");
      list.className = "key-list";
      for (const one of deps.keymap().filter((entry) => entry.group === group)) {
        const row = document.createElement("li");
        const keys = document.createElement("kbd");
        keys.textContent = bindingWords(one);
        const meaning = document.createElement("span");
        meaning.textContent = typeof one.does === "function" ? one.does() : one.does;
        row.append(keys, meaning);
        list.append(row);
      }
      groups.push(heading, list);
      if (group === deps.viewGroup) {
        const note = document.createElement("p");
        note.className = "hint";
        note.textContent = viewKeysNote(mod);
        groups.push(note);
      }
    }
    el("keyboard-keys").replaceChildren(...groups);
  }

  return { bindingWords, controlWords, rowWords, viewWords, sendWords, render };
}
