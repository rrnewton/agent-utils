
// Sending from the channel's message box (`#300 reply-marks-read`; `#624
// voice-page-modularity`, moved from the legacy script into view/composer; mu-readcore):
// the box's draft remembered and restored per channel/thread, and Send invoking the
// outbox's narrow enqueue capability with the destination captured here, never re-read
// from the DOM selection downstream.

/** What sending from the box asks of the page. */
export interface ChannelSendDependencies {
  composerKeys: { onKey(event: KeyboardEvent, send: () => void, box: EventTarget | null): boolean };
  el(id: string): HTMLInputElement & HTMLElement;
  selectedChannelId(): string;
  composerState(): { key: string };
  selectionThreadId(): string | null;
  /** Show or hide `node`, only where that is a change (`setHiddenIfChanged`). */
  setHiddenIfChanged(node: HTMLElement, hidden: boolean): void;

  knownWritable(channel: string): boolean;
  rootThisStarts(channel: string, threadId: string | null): string | null;
  queueOutgoingMessage(request: { channel: string; threadId: string | null; replyTo: null; text: string; marksRead: string | null; raw?: boolean }): Promise<unknown>;
  channelDrafts: {
    get(key: string): string | undefined;
    set(key: string, text: string): void;
    delete(key: string): void;
    save(): boolean;
  };
  storageOkay(): boolean;
  /** `#1840`: the box's words as typed, for cross-device sync; absent, no sync. */
  onDraftTyped?(text: string): void;
  /** `#1840`: the composer was restored for a channel/thread. */
  onComposerRestored?(): void;
  /** `#1840`: the draft went out or was discarded. */
  onDraftCleared?(): void;
  /**
   * `#2884 vibe-talk-scheduled-send-and-drafts-list`: the time Send later armed for this one press,
   * taken (so it is used once), or null for a plain Send.
   */
  takeScheduleArm?(): { readonly at: number } | null;
  /**
   * `#2884`: hand `request` to the server to post at `arm.at` in place of the outbox; resolves
   * whether the server holds it. Refused, the words stay in the box.
   */
  scheduleRequest?(request: { channel: string; threadId: string | null; replyTo: null; text: string; raw?: boolean }, arm: { readonly at: number }): Promise<boolean>;
  noteDraft(kind: string, key: string, channel: string, held: boolean): void;
  fitBox(box: HTMLElement): void;
  /** The writing in the box that held the view (`#1839`) is over, until more is typed. */
  releaseComposerHold(): void;
  /** Whether a composer in this list stands fitted to the on-screen keyboard (`#610`). */
  keyboardFitted(): boolean;
  /** Take this list to its newest line (only for the fitted regime above). */
  scrollToNewest(): void;
  draftRefusedWords: string;
  renderChannelNavigation(): void;
  renderDraftChip(): void;
}

/** The box's send commands: the legacy names, unchanged. */
export interface ChannelSend {
  sendChannelMessage(): Promise<void>;
  /** Cancel under the box: ask first where it holds words, else drop the keyboard (`#1135 raw-message-page`). */
  cancelChannelMessage(): void;
  /** The answer to Cancel's "Discard this draft?" (`#1135 raw-message-page`, `#846 draft-chip-honest`). */
  answerChannelDiscard(discard: boolean): void;
  rememberChannelDraft(): void;
  restoreChannelComposer(): void;
  saveChannelDrafts(): boolean;
  channelComposerKey(): string;
  onComposerKey(event: KeyboardEvent, send: () => void, box?: EventTarget | null): boolean;
}

/** Sending from the box over `deps`. */
export function createChannelSend(deps: ChannelSendDependencies): ChannelSend {
  const el = deps.el;
  const selectedChannelId = deps.selectedChannelId;
  const queueOutgoingMessage = deps.queueOutgoingMessage;
  const channelDrafts = deps.channelDrafts;
  const noteDraft = deps.noteDraft;
  const renderChannelNavigation = deps.renderChannelNavigation;
  const renderDraftChip = deps.renderDraftChip;
  const composerState = deps.composerState;
  const knownChannel = (channel: string) => ({ writable: deps.knownWritable(channel) });
  const rootThisStarts = deps.rootThisStarts;
  const outbox = { storageOkay: () => deps.storageOkay() };
  const selection = () => ({ threadId: deps.selectionThreadId() });
  const composerKeys = deps.composerKeys;
  const fitGrowingBox = deps.fitBox;
  const CHANNEL_DRAFT_REFUSED = deps.draftRefusedWords;

async function sendChannelMessage() {
  const key = composerState().key;
  const channel = selectedChannelId();
  const text = el("channel-compose-text").value;
  if (knownChannel(channel)?.writable === false) {
    el("channel-compose-state").textContent = "This channel is read-only.";
    return;
  }
  if (!text.trim() || !channel) return;
  // `#1983 vibe-talk-all-view-send-flash`. From the moment Send is pressed, not
  // after the clear: the first redraw the send brings (the outgoing row's) is
  // already one the holders would otherwise keep the box through, by the hold
  // the typing left, and move the reader's rows for it.
  deps.releaseComposerHold();
  // Fitted to the keyboard (`#610`), the reader's place is the box on the keys and
  // the list's foot under it: a send there still goes to the newest, as the fitted
  // regime has always stood. Anywhere else a send scrolls nothing (`#1983`).
  const fitted = deps.keyboardFitted();
  rememberChannelDraft();
  // `#1135 raw-message-page`. Ticked for this send alone, the words go exactly as typed; the choice
  // is taken here, with the text, and is never kept for the next message.
  const raw = el("channel-raw").checked === true;
  // `#300 reply-marks-read`. The first reply in a thread nobody has answered marks its root, as Reply
  // on the root would; a later one marks nothing, and the main channel's box never does.
  const request = {
    channel, threadId: selection().threadId, replyTo: null, text,
    marksRead: rootThisStarts(channel, selection().threadId),
    ...(raw ? { raw: true } : {}),
  };
  // `#2884`: Send later armed this press: the server holds the words for its time, and only once it
  // does does the box clear; refused, the words stay where they are.
  const arm = deps.takeScheduleArm?.() ?? null;
  let completion: Promise<unknown>;
  if (arm && deps.scheduleRequest) {
    if (!await deps.scheduleRequest(request, arm)) return;
    completion = Promise.resolve();
  } else {
    completion = queueOutgoingMessage(request);
  }
  channelDrafts.delete(key);
  deps.onDraftCleared?.();
  // A failed outbox write leaves the previous durable draft available as a last resort.
  if (outbox.storageOkay()) saveChannelDrafts();
  noteDraft("composer", key, String(channel), false);
  el("channel-compose-text").value = "";
  el("channel-raw").checked = false;
  fitGrowingBox(el("channel-compose-text"));
  el("channel-compose-state").textContent = "";
  // `#1983 vibe-talk-all-view-send-flash`. No scroll on Send, fitted regime aside:
  // taking the reader to the foot here moved every row on screen by the outgoing
  // row's height while the post was on its way, and the answer's follow moved them
  // again by the new row's. The reader stays on the messages they were looking at;
  // the sent row lands at the foot and the newest-line jump is offered for it.
  if (fitted) deps.scrollToNewest();
  await completion;
}

/**
 * `#1135 raw-message-page`. Cancel under the box, as the reply's Cancel (`#846 draft-chip-honest`):
 * with words it would keep as a draft, it asks first, "Discard this draft?", under the row
 * (`answerChannelDiscard`); with none, the keyboard goes down at once.
 */
function cancelChannelMessage() {
  if (el("channel-compose-text").value.trim()) {
    deps.setHiddenIfChanged(el("channel-discard"), false);
    // Into view as it takes the focus: under the box, it may open below the list's foot.
    el("channel-discard-no").focus();
    return;
  }
  discardChannelDraft();
}

/**
 * The answer to "Discard this draft?": Yes empties the box, so the draft is gone from the page and
 * the device, and drops the keyboard; No leaves the box as it was, focused.
 */
function answerChannelDiscard(discard: boolean) {
  deps.setHiddenIfChanged(el("channel-discard"), true);
  if (!discard) {
    el("channel-compose-text").focus({ preventScroll: true });
    return;
  }
  discardChannelDraft();
}

/** Take the box's words away for good and put the keyboard down: Cancel's own act, asked or not. */
function discardChannelDraft() {
  const key = composerState().key;
  deps.setHiddenIfChanged(el("channel-discard"), true);
  el("channel-compose-text").value = "";
  channelDrafts.delete(key);
  deps.onDraftCleared?.();
  // As `rememberChannelDraft`: a save the browser refuses is said where the box is, on failure only —
  // without it, what the device still holds would come back on a reload as if never discarded.
  const saved = saveChannelDrafts();
  noteDraft("composer", key, String(selectedChannelId() || ""), false);
  fitGrowingBox(el("channel-compose-text"));
  el("channel-compose-state").textContent = !saved
    ? CHANNEL_DRAFT_REFUSED
    : knownChannel(selectedChannelId())?.writable === false
      ? "This channel is read-only."
      : "";
  renderDraftChip();
  el("channel-compose-text").blur();
}


function rememberChannelDraft() {
  if (!composerState().key) return;
  const text = el("channel-compose-text").value;
  const before = channelDrafts.get(composerState().key) || "";
  // `#846 draft-chip-honest`. Blank words are no draft, and are not kept.
  if (text.trim()) channelDrafts.set(composerState().key, text);
  else channelDrafts.delete(composerState().key);
  if (!saveChannelDrafts()) {
    el("channel-compose-state").textContent = CHANNEL_DRAFT_REFUSED;
  }
  // `#819 voice-page-quoted-reply-and-draft-chip`. Found again by the Draft chip; no newer for being unchanged.
  if (text !== before) noteDraft("composer", composerState().key, String(selectedChannelId() || ""), Boolean(text.trim()));
  deps.onDraftTyped?.(text);
}

function restoreChannelComposer() {
  composerState().key = channelComposerKey();
  const channel = selectedChannelId();
  const readOnly = knownChannel(channel)?.writable === false;
  el("channel-compose-text").value = channelDrafts.get(composerState().key) || "";
  el("channel-compose-state").textContent = readOnly
    ? "This channel is read-only."
    : "";
  el("channel-compose-text").disabled = false;
  el("channel-send").disabled = !channel || readOnly;
  // A discard question left open on the box that was belongs to its words, not these.
  deps.setHiddenIfChanged(el("channel-discard"), true);
  renderChannelNavigation();
  // `#340 composer-grow-box`. The draft put back is the box's height too.
  fitGrowingBox(el("channel-compose-text"));
  // `#819 voice-page-quoted-reply-and-draft-chip`. Another channel's drafts, or this one's again.
  renderDraftChip();
  deps.onComposerRestored?.();
}

function saveChannelDrafts() {
  return channelDrafts.save();
}

function channelComposerKey() {
  return JSON.stringify([selectedChannelId(), selection().threadId]);
}


function onComposerKey(event: KeyboardEvent, send: () => void, box: EventTarget | null = event && event.target): boolean {
  return composerKeys.onKey(event, send, box);
}

// How long after a paste an Enter is part of it (`PASTE_ENTER_MS`), when each box last took one, each
// box's new-line key (`NEWLINE_KEYS`) and putting a new line in a box (`insertNewline`) are
// web/src/view/composer's (`paste-never-sends`, `#575 mobile-keyboard-compose`).

/** A message box's `beforeinput`, `input` or `paste`, noted (`composerKeys`). `paste-never-sends`. */

  return { sendChannelMessage, cancelChannelMessage, answerChannelDiscard, rememberChannelDraft, restoreChannelComposer, saveChannelDrafts, channelComposerKey, onComposerKey };
}
