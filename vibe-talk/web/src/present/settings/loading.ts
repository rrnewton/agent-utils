// What Settings says when the Message loading choice changes (`#2862 vibe-talk-windowed-lists-setting`).
// The choice and its numbers are core/settings/loading.ts's; the control is web/src/view/settings's.

import type { MessageLoading } from "../../core/settings/index.ts";

/** What each choice does, in the reader's words. */
const MESSAGE_LOADING_WORDS: Readonly<Record<MessageLoading, string>> = Object.freeze({
  lazy: "Lazy: this device keeps the fewest messages and reads older ones only when you reach the top.",
  balanced: "Balanced: this device keeps a small window of messages and reads older ones when you reach the top.",
  eager: "Eager: this device reads older messages before you reach the top and keeps more of them.",
});

/** What Settings says of the choice just made: kept, or refused by the browser and so not in force. */
const messageLoadingWords = (saved: boolean, choice: MessageLoading): string => saved
  ? `Saved. ${MESSAGE_LOADING_WORDS[choice]}`
  : "This browser refused to store the choice (private browsing does this), so messages load as Balanced.";

export { MESSAGE_LOADING_WORDS, messageLoadingWords };
