// The Go to message box (`#2927 goto-message`): a small modal over the page
// where the reader pastes a message number — in whatever shape an agent
// produced it — and jumps to that message. The reading of the text is the
// foundation's (`readGotoText`); the numbers are the server's (the resolve
// read); the jump is navigation's (`jumpToGotoRef`), so the landing and its
// Back level are a tapped reference's own. What resolves to nothing stays in
// the box with plain words: the server's where the server refused, this
// module's where the text named nothing to ask about.

import { readGotoText } from "../../foundation/index.ts";
import type { MessageLinkRef } from "../../foundation/index.ts";

/** What the resolve read answers: the reference a typed text names. */
export interface GotoResolved {
  readonly service: string;
  readonly channelId: string;
  readonly kind: string;
  readonly message: string | null;
  readonly thread: string | null;
}

/** One resolve ask: a number, a slug, or a pasted link. */
export type GotoAsk =
  | { readonly kind: "message" | "thread"; readonly n: number }
  | { readonly slug: string }
  | { readonly url: string };

/** What the box is handed by the page. */
export interface GotoMessageDependencies {
  el(id: string): HTMLElement;
  /** The channel on screen, or "" when none is. */
  selectedChannelId(): string;
  /** Whether `channel` is one this server reads. */
  channelRead(channel: string): boolean;
  /** Resolve `ask` in `channel`; rejects with the server's plain words as `detail`. */
  resolveRef(channel: string, ask: GotoAsk): Promise<GotoResolved>;
  /** Jump to `ref` as a short reference's tap does (`shortKind`), or a message link's. */
  jump(shortKind: "thread" | "email" | null, ref: MessageLinkRef, opts?: { drafts?: boolean }): Promise<void>;
  /** Whether the Drafts list is up (`#2884`): a jump taken over it returns to it on Back. */
  draftsOpen?(): boolean;
  /** Keep the history entries in step with what is open. */
  scheduleBackSync(): void;
  /** Settle the focus where the reader was, after the box closes with nothing to return it to. */
  settleFocus(): void;
}

/** The box, as the page calls it. */
export interface GotoMessage {
  /** Open the box (or focus it again, text kept); whether it is open. `drafts`: it opened over the Drafts list. */
  open(drafts?: boolean): boolean;
  /** Close the box, the focus back where it was; whether it was open. */
  close(): boolean;
  /** Whether the box is open. */
  isOpen(): boolean;
  /** Wire the box's own controls. Called once. */
  wire(): void;
}

/** Make the box from the page's channel, resolve read, and jump. */
export function createGotoMessage(deps: GotoMessageDependencies): GotoMessage {
  const box = (): HTMLElement => deps.el("goto-message");
  const field = (): HTMLInputElement => deps.el("goto-message-field") as HTMLInputElement;
  const errorBox = (): HTMLElement => deps.el("goto-message-error");
  /** What held the focus when the box opened, to give it back on close. */
  let returnTo: HTMLElement | null = null;
  /** Whether the box opened over the Drafts list (`#2884`): its jump's Back reopens it. */
  let fromDrafts = false;
  let resolving = false;

  function isOpen(): boolean {
    return !box().hidden;
  }

  function say(words: string | null): void {
    const error = errorBox();
    error.textContent = words ?? "";
    error.hidden = words === null;
    field().setAttribute("aria-invalid", words === null ? "false" : "true");
  }

  function open(drafts = false): boolean {
    if (!isOpen()) {
      const held = document.activeElement as HTMLElement | null;
      returnTo = held && held !== document.body && typeof held.focus === "function" ? held : null;
      fromDrafts = drafts;
      box().hidden = false;
      say(null);
      deps.scheduleBackSync();
    }
    const input = field();
    input.focus();
    if (typeof input.select === "function") input.select();
    return true;
  }

  function close(): boolean {
    if (!isOpen()) return false;
    box().hidden = true;
    say(null);
    deps.scheduleBackSync();
    if (returnTo && returnTo.isConnected !== false && typeof returnTo.focus === "function") {
      returnTo.focus({ preventScroll: true });
    } else {
      deps.settleFocus();
    }
    returnTo = null;
    return true;
  }

  /** Close for a jump: the landing settles the focus, so the box only goes away. */
  function closeForJump(): void {
    box().hidden = true;
    say(null);
    returnTo = null;
  }

  async function land(shortKind: "thread" | "email" | null, ref: MessageLinkRef): Promise<void> {
    const drafts = fromDrafts;
    closeForJump();
    await deps.jump(shortKind, ref, drafts ? { drafts: true } : undefined);
  }

  async function submit(): Promise<void> {
    if (resolving || !isOpen()) return;
    const reading = readGotoText(field().value);
    if (reading.kind === "none") {
      say("That is not a message number, a thread, or a message link. " +
        "Try a number like 1863, :thread:60, or paste a message link.");
      return;
    }
    if (reading.kind === "issue") {
      say(`${reading.n} is an issue number, not a message number. ` +
        "This box goes to messages; issues live in the tracker.");
      return;
    }
    if (reading.kind === "ref") {
      if (!deps.channelRead(reading.ref.channel)) {
        say("That link names a channel this server does not read.");
        return;
      }
      await land(reading.shortKind === "thread" ? "thread" : null, reading.ref);
      return;
    }
    const channel = deps.selectedChannelId();
    if (!channel) {
      say("There is no channel here to go to a message in yet.");
      return;
    }
    const ask: GotoAsk = reading.kind === "link" ? { url: reading.url }
      : reading.kind === "thread-slug" ? { slug: reading.slug }
      : { kind: reading.kind, n: reading.n };
    const shortKind = reading.kind === "thread" || reading.kind === "thread-slug" ? "thread"
      : reading.kind === "message" ? "email" : null;
    resolving = true;
    try {
      const resolved = await deps.resolveRef(channel, ask);
      await land(shortKind, {
        service: resolved.service,
        channel: resolved.channelId,
        message: resolved.message,
        thread: resolved.thread,
      });
    } catch (error) {
      const detail = (error as { detail?: unknown } | null)?.detail;
      say(typeof detail === "string" && detail
        ? detail
        : "That could not be resolved. Check the number and try again.");
      field().focus();
    } finally {
      resolving = false;
    }
  }

  function wire(): void {
    field().addEventListener("keydown", (event: Event) => {
      const key = event as KeyboardEvent;
      if (key.key !== "Enter" || key.isComposing) return;
      key.preventDefault();
      key.stopPropagation();
      void submit();
    });
    deps.el("goto-message-go").addEventListener("click", () => void submit());
    deps.el("goto-message-close").addEventListener("click", () => close());
    // A tap on the backdrop itself, not the card, closes the box.
    box().addEventListener("click", (event: Event) => {
      if (event.target === box()) close();
    });
    deps.el("goto-message-open").addEventListener("click", () => open(deps.draftsOpen?.() ?? false));
  }

  return { open, close, isOpen, wire };
}
