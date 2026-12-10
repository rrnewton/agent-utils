// Hand-written declarations for the browser globals voice.js reads that TypeScript's DOM library
// does not describe. The wire contract's types are generated separately, in contract.d.ts.

interface Window {
  /** Safari's prefixed Web Audio constructor, used when `AudioContext` is absent. */
  webkitAudioContext?: typeof AudioContext;
  /**
   * `#304 back-gesture-in-app`. The Navigation API (Chrome 102 on), of which the page reads only where in
   * the tab's history it is: to tell a Back from a Forward, and how many of its own entries are under the
   * one it opened on. Not yet in TypeScript's DOM library.
   */
  navigation?: { readonly currentEntry: NavigationHistoryEntry | null };
}

interface Navigator {
  /**
   * `#429 keyboard-hides-bar`. The VirtualKeyboard API (Chrome 94 on), of which the page reads only the
   * on-screen keyboard's height and hears when it changes. Absent in Safari and Firefox. Not yet in
   * TypeScript's DOM library.
   */
  virtualKeyboard?: EventTarget & { readonly boundingRect: DOMRectReadOnly };
}

interface HTMLLIElement {
  /**
   * The message objects a rendered row stands for: one on an ordinary row, several on a combined
   * one. Set by voice.js when it draws the row.
   */
  messages?: VibeTalk.Message[];
  /**
   * `#211 link-filter`. The text the Links filter reads a row's links from, on a row that does not
   * stand for channel messages: a voice turn, or a message still being sent.
   */
  linkText?: string;
  /** `#228 reply-visible`. A channel row's Reply button, whose label says how many replies it has. */
  replyButton?: HTMLButtonElement;
  /** `#228 reply-visible`. A reply's arrow, on its row, for the pass that asks which arrows meet the row above; null once settled as arrowless (`#1976 vibe-talk-client-perf`, `replyArrowOf`). */
  replyArrowButton?: HTMLButtonElement | null;
  /** `#1976 vibe-talk-client-perf`. A row's thread-replies chip, or null where it was dressed without one (`threadRepliesChipOf`). */
  threadRepliesChip?: HTMLButtonElement | null;
  /** `#228 reply-visible`. The circle on the row's lower-left corner, while it has one: the way down to a reply. */
  replyMarker?: HTMLButtonElement | null;
  /** `#193 compose-draft-loss`. A channel row's Draft, shown while a reply to it is saved unsent. */
  draftMarker?: HTMLButtonElement;
}

interface HTMLElement {
  /**
   * `#240 reading-bookmark`. The bookmark's line on the row it is drawn above, made once and kept on
   * the row, as a collapsed run's line is. Set by web/src/view/channel/bookmark.ts (`bookmarkLineOf`).
   */
  bookmarkLine?: HTMLElement;
}
