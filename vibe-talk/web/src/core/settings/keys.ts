// The keys of the settings the server keeps for every one of the owner's devices (`#457
// settings-server-side`; `#624 voice-page-modularity`, moved from the legacy script). The full
// inventory and its reasons are in `src/client_settings.rs`.

/** Every device-storage key whose setting the server keeps. Keep beside `SYNCED_KEYS` in
 * `src/client_settings.rs` — a test there compares the two lists. */
export const SYNCED_SETTING_KEYS: readonly string[] = [
  "vibe-talk.voice.resume",
  "vibe-talk.voice.relay",
  "vibe-talk.voice.read-audio-source",
  "vibe-talk.voice.read-speed",
  // `#552 wit-tts-provider`. The Wit.ai voice chosen in Settings.
  "vibe-talk.voice.wit-voice",
  "vibe-talk.voice.prompts",
  "vibe-talk.voice.mic",
  "vibe-talk.voice.read-mode",
  "vibe-talk.voice.mark-own-read",
  "vibe-talk.voice.hide-empty",
  // `#3453 vibe-talk-system-messages`. Show system messages, in Messages: off unless the kept
  // value is 1. Reserved by the contract slice while nothing reads it, so `#3469`'s toggle needs no
  // server edit; the page will translate it into `include_system=true` rather than sending it.
  "vibe-talk.voice.show-system-messages",
  "vibe-talk.voice.combine",
  "vibe-talk.voice.rich-headers",
  // `#543 in-app-message-links`. Whether a link to a message opens it here.
  "vibe-talk.voice.in-app-links",
  // `#580 open-in-chat-jump`. The view a sent card's Open in channel lands in.
  "vibe-talk.voice.open-in-view",
  // `#1321 after-done-setting`. What e does after marking Done: stay, next message, or next unread.
  "vibe-talk.voice.after-done",
  // `#1845 vibe-talk-appearance-setting`. Light, Dark or System.
  "vibe-talk.voice.appearance",
  // `#1961 vibe-talk-colour-themes`. The accent-family preset.
  "vibe-talk.voice.colour-theme",
  // `#2155 vibe-talk-theme-settings-pane`. Per-scheme Default/Custom configurations.
  "vibe-talk.voice.theme-light",
  "vibe-talk.voice.theme-dark",
  // `#2006 vibe-talk-documents-react`. Where a Documents React posts.
  "vibe-talk.voice.documents-react-policy",
  "vibe-talk.voice.collapsed-lines",
  "vibe-talk.voice.hidden-link-kinds",
  // `#620 link-url-chip`. Whether the Links view writes each link as its address.
  "vibe-talk.voice.link-raw-urls",
  // `#564 message-summary-toggle`. Summarize collapsed messages; the server reads it too, and
  // generates no message summary while it is off.
  "vibe-talk.voice.summarize-collapsed",
  "vibe-talk.voice.threads-unpacked",
  // `#2691 vibe-talk-thread-list-pack-unpack-last-k`. Unpacked's scope and the reader's K.
  "vibe-talk.voice.threads-unpack-scope",
  "vibe-talk.voice.threads-unpack-last-k",
  "vibe-talk.voice.thread-card-states",
  "vibe-talk.voice.threads-main",
  "vibe-talk.voice.thread-order",
  "vibe-talk.voice.thread-card-folded",
  // `#522 thread-card-max-lines`. K, the most lines a thread card shows of its root; the server
  // reads it too, to name a thread whose root is longer from its first reply.
  "vibe-talk.voice.thread-card-max-lines",
  // `#728 vt-quote-read-threshold`. How much of a message a reply's quote must cover to mark it read.
  "vibe-talk.voice.quote-read-percent",
  // Mark read on reply: whether a sent reply marks what it answers read at all, and the two
  // guards that can hold it back (a small quote, Fold read). All on unless turned off.
  "vibe-talk.voice.mark-read-on-reply",
  "vibe-talk.voice.mark-read-quote-guard",
  "vibe-talk.voice.mark-read-fold-guard",
  "vibe-talk.voice.mark-read-nonquote",
  "vibe-talk.voice.mark-read-final-guard",
  "vibe-talk.voice.mark-read-first-guard",
  "vibe-talk.voice.mark-read-first-percent",
  "vibe-talk.voice.mark-read-long-words",
  // `#488 slack-app-agents`. Who is who: which account is the owner, the coding agent, a person or
  // another bot, chosen once for every device. The census of who spoke where stays local: a cache.
  "vibe-talk.voice.identities",
  // `#1265 documents-star-hide`. Per-document starred/hidden state, as JSON by document key.
  "vibe-talk.voice.doc-states",
  // `#3400 document-bookmarks`. Each document's bookmark, in a key of its own: a tab from before
  // bookmarks rewrites doc-states whole on its next star, and can't write a key it never heard of.
  "vibe-talk.voice.doc-bookmarks",
  // `#2714 vibe-talk-glossary-hide-terms`. Hidden glossary display terms, as a JSON array.
  "vibe-talk.voice.glossary-hidden",
  // `#2720 vibe-talk-summaries-banner-dismiss`. The dismissed summaries-health failure's
  // identity (class and kind), so the banner stays down for that failure on every device.
  "vibe-talk.voice.summarizer-banner-dismissed",
  // `#1840 vibe-talk-draft-sync-across-devices`. Whether drafts auto-sync.
  "vibe-talk.draft-autosync",
  // `#3418 hide-channel`. Channels hidden from the bar's picker, as a JSON
  // array of ids. Display only: the server's list, search and the CLI are
  // untouched, which is what separates Hide from Remove.
  "vibe-talk.voice.picker-hidden-channels",
];

/** `#488 slack-app-agents`. Who is who: which account is the owner, the coding agent, a person or
 * another bot, chosen once for every device. Two devices' choices merge on the first read. */
export const IDENTITY_KEY = "vibe-talk.voice.identities";
