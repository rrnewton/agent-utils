// A message popped out into a window of its own (`#2863 vibe-talk-message-pop-out`). The owner,
// 2026-11-22: on desktop, a message that references several other messages kept open beside the
// main window as a floating index, each reference clicked to drive the main window back to it.
//
// THE MAIN PAGE DRAWS THE WINDOW; NOTHING IN IT RUNS. The ⋯ menu's Open in window opens a blank
// window of this page's origin and draws the message into it: the page's own stylesheets by their
// own addresses, the main document's root attributes (theme, text size, rich headers), a header,
// and the body as the page's own renderer draws it — rendered afresh, so the whole text and never
// the row's folded state — imported as a clone, so not one listener of the main document comes
// with it. No second copy of the app starts: no script, no live connection, no read of its own.
//
// ITS LINKS DRIVE THE MAIN WINDOW. One click listener on the drawing routes each in-app link back
// to the page that drew it: a message link to the main window's jump (the `#2080` stay rule and
// its landed-or-reason contract), a document link to the reader. A modified click and every
// outside link are the browser's, in a new tab; nothing navigates the window away from its drawing.
//
// IT BELONGS TO THE PAGE THAT DREW IT. When that page goes away (`pagehide`: a reload, a close),
// every window it drew is marked stale — a banner naming the fix, and its in-app links and buttons
// made inert in the markup itself, since no listener of a page that is gone can be trusted to run.
// A window the reader closed is forgotten.

import type { Message } from "../../contract/index.ts";
import type { MessageLinkRef } from "../../foundation/index.ts";
import { messageLinkRef } from "../../foundation/index.ts";
import { fullLocalTime } from "../../present/time/index.ts";

/** The window's shape: a popup, narrow enough to stand beside the main window. */
export const POPOUT_FEATURES = "popup,width=560,height=720";

/** What the stale banner says: the main window it belonged to is gone, and how to get a live one. */
export const POPOUT_STALE_WORDS =
  "The main window reloaded or closed, so links here no longer reach it. Reopen this message from its ⋯ menu.";

/** What the page needs to open, draw and serve a popped-out message. */
export interface MessagePopoutsDependencies {
  /** `window.open("", name, features)`, or null where the browser opened nothing. */
  openWindow(name: string, features: string): Window | null;
  /** The addresses of the page's own stylesheets, in order. */
  stylesheets(): string[];
  /** The main document's root attributes, as name and value, mirrored onto each window's root. */
  rootAttributes(): Array<[string, string]>;
  /** The page's body renderer: `messages` drawn into `body`, as a row draws them. */
  renderBodyInto(body: HTMLElement, messages: Message[]): void;
  /** The channel's name as the page says it, without the `#`. */
  channelLabel(channel: string): string;
  /** Whether a message link is this app's to open (`keepsInApp`). */
  keepsInApp(ref: MessageLinkRef): boolean;
  /** A message link tapped in a window: the main window's jump. `shortKind` is a short reference's kind. */
  followLink(ref: MessageLinkRef, shortKind: string | null): void;
  /** A document link tapped in a window: the main window opens the document. */
  openDocument(key: string): void;
  /** A link whose mark this page cannot read: say so in the main window (newer than this page). */
  staleLink(): void;
  /** The window's Show in main window: land the popped message itself in the main window. */
  showPopped(channel: string, message: Message): void;
  /** The browser opened no window (pop-ups blocked): say so, persistently, with the fix. */
  blocked(): void;
  /** Ask the main window to take the focus back (a browser may decline). */
  focusMain(): void;
}

/** The pop-outs' commands and questions. */
export interface MessagePopouts {
  /** Open (or bring forward and draw again) the window for `messages` of `channel`; null where none opened. */
  open(channel: string, messages: readonly Message[]): Window | null;
  /** The main page is going away: mark every open window stale. */
  staleAll(): void;
  /**
   * The credential is gone (`#3469` review): every window is blanked and
   * closed, and the map goes with them. These are separate windows holding
   * whole messages — author, channel and rendered body — that nothing else
   * on the page touches, and `staleAll()` only banners them, which leaves
   * the words standing for a token that may no longer read them.
   */
  forget(): void;
  /** Mirror the main document's root attributes onto every open window again. */
  mirror(): void;
  /** The windows open now, by name. */
  openNames(): string[];
}

/** One drawn window. */
interface Popout {
  readonly name: string;
  readonly win: Window;
  readonly channel: string;
  readonly messages: Message[];
  /** The drawing's root: its listener goes with it when the window is drawn again. */
  root: HTMLElement;
  /** The root attributes last mirrored, so one the main document drops is dropped here too. */
  mirrored: string[];
  stale: boolean;
}

/** A window name of this page's own alphabet: the same message is always the same window. */
export function popoutName(channel: string, id: string): string {
  const safe = (text: string): string => String(text).replace(/[^A-Za-z0-9_-]/g, "_");
  return `vibe-talk-message-${safe(channel)}-${safe(id)}`;
}

/** Whether a click asks for another tab or a menu, which is the browser's to answer. */
function modifiedClick(event: { ctrlKey?: boolean; metaKey?: boolean; shiftKey?: boolean; altKey?: boolean; button?: number }): boolean {
  return Boolean(event.ctrlKey || event.metaKey || event.shiftKey || event.altKey || (event.button || 0) > 0);
}

/** Each element under `node`, depth first, `node` itself excluded. */
function eachElement(node: Element, visit: (element: Element) => void): void {
  for (const kid of Array.from(node.children || [])) {
    visit(kid);
    eachElement(kid, visit);
  }
}

/** The link a click inside `root` was on: the anchor at or above `target`, no higher than `root`. */
function anchorOf(target: unknown, root: Element): Element | null {
  let node = target as Element | null;
  for (let depth = 0; node && depth < 32; depth += 1) {
    if (String(node.tagName || "").toLowerCase() === "a") return node;
    if (node === root) return null;
    node = node.parentNode as Element | null;
  }
  return null;
}

export function createMessagePopouts(deps: MessagePopoutsDependencies): MessagePopouts {
  const open = new Map<string, Popout>();

  /** Forget the windows the reader closed. */
  function prune(): void {
    for (const [name, popout] of open) {
      let closed = true;
      try {
        closed = Boolean(popout.win.closed);
      } catch {
        closed = true;
      }
      if (closed) open.delete(name);
    }
  }

  function mirrorOnto(popout: Popout): void {
    const root = popout.win.document.documentElement;
    const now = deps.rootAttributes();
    const names = now.map(([name]) => name);
    for (const name of popout.mirrored) if (!names.includes(name)) root.removeAttribute(name);
    for (const [name, value] of now) root.setAttribute(name, value);
    popout.mirrored = names;
  }

  /** Route a click in the drawing: an in-app link goes to the main window, the rest to the browser. */
  function route(popout: Popout, event: Event): void {
    const anchor = anchorOf(event.target, popout.root);
    if (!anchor) return;
    if (popout.stale) {
      // The markup is already inert (`staleAll`); a listener that still runs keeps it so.
      if (anchor.hasAttribute("data-msg") || anchor.hasAttribute("data-doc")) event.preventDefault();
      return;
    }
    if (modifiedClick(event as MouseEvent)) return;
    const docKey = anchor.getAttribute("data-doc");
    if (docKey) {
      event.preventDefault();
      deps.openDocument(docKey);
      deps.focusMain();
      return;
    }
    const mark = anchor.getAttribute("data-msg");
    if (mark === null || mark === "") return;
    const ref = messageLinkRef(mark);
    if (!ref) {
      event.preventDefault();
      deps.staleLink();
      deps.focusMain();
      return;
    }
    // A link to a channel this app does not read is an outside link: the browser's, in a new tab.
    if (!deps.keepsInApp(ref)) return;
    event.preventDefault();
    deps.followLink(ref, anchor.getAttribute("data-shortref"));
    deps.focusMain();
  }

  function draw(popout: Popout): void {
    const doc = popout.win.document;
    const message = popout.messages[0] as Message;
    const label = deps.channelLabel(popout.channel);
    const author = message.author_is_bot ? `${message.author} (bot)` : String(message.author || "");
    const when = fullLocalTime(message);
    doc.title = [author, label ? `#${label}` : "", when].filter(Boolean).join(" · ");
    mirrorOnto(popout);

    const sheets = deps.stylesheets().map((href) => {
      const link = doc.createElement("link");
      link.setAttribute("rel", "stylesheet");
      link.setAttribute("href", href);
      return link;
    });
    doc.head.replaceChildren(...sheets);

    const root = doc.createElement("div");
    root.className = "popout";
    const stale = doc.createElement("p");
    stale.className = "popout-stale";
    stale.setAttribute("role", "status");
    stale.textContent = POPOUT_STALE_WORDS;
    stale.hidden = true;
    const head = doc.createElement("div");
    head.className = "popout-head";
    const who = doc.createElement("span");
    who.className = "popout-author";
    who.textContent = author;
    const where = doc.createElement("span");
    where.className = "popout-channel";
    where.textContent = label ? `#${label}` : "";
    const time = doc.createElement("span");
    time.className = "popout-time";
    time.textContent = when;
    const show = doc.createElement("button");
    show.className = "popout-show";
    show.setAttribute("type", "button");
    show.setAttribute("title", "Land this message in the main window");
    show.textContent = "Show in main window";
    show.addEventListener("click", () => {
      if (popout.stale) return;
      deps.showPopped(popout.channel, message);
      deps.focusMain();
    });
    head.append(who, where, time, show);

    // The body as a row draws it, rendered afresh and imported as a clone: the whole text, and no
    // listener of the main document (each would act on the main page's columns, not this window).
    const drawn = document.createElement("div");
    drawn.className = "body";
    deps.renderBodyInto(drawn, popout.messages);
    const body = doc.importNode(drawn, true) as HTMLElement;
    // An outside link opens a new tab, never this window: the drawing is all it is for.
    eachElement(body, (element) => {
      if (String(element.tagName || "").toLowerCase() !== "a" || !element.getAttribute("href")) return;
      element.setAttribute("target", "_blank");
      if (!element.getAttribute("rel")) element.setAttribute("rel", "noopener noreferrer");
    });
    const card = doc.createElement("article");
    card.className = "popout-message";
    card.setAttribute("data-id", String(message.id));
    card.append(body);

    root.append(stale, head, card);
    root.addEventListener("click", (event: Event) => route(popout, event));
    popout.root = root;
    popout.stale = false;
    doc.body.className = "popout-body";
    doc.body.replaceChildren(root);
  }

  function markStale(popout: Popout): void {
    if (popout.stale) return;
    popout.stale = true;
    const root = popout.root;
    root.setAttribute("data-stale", "");
    for (const kid of Array.from(root.children || [])) {
      if ((kid as HTMLElement).className === "popout-stale") (kid as HTMLElement).hidden = false;
    }
    // Inert in the markup itself: the page whose listener served these is going away.
    eachElement(root, (element) => {
      const tag = String(element.tagName || "").toLowerCase();
      if (tag === "button") (element as HTMLButtonElement).disabled = true;
      if (tag === "a" && (element.hasAttribute("data-msg") || element.hasAttribute("data-doc"))) {
        const href = element.getAttribute("href");
        if (href !== null) element.setAttribute("data-href", href);
        element.removeAttribute("href");
        element.setAttribute("aria-disabled", "true");
      }
    });
  }

  return {
    open(channel, messages) {
      const first = messages[0];
      if (!first) return null;
      prune();
      const name = popoutName(channel, String(first.id));
      let win: Window | null = null;
      try {
        win = deps.openWindow(name, POPOUT_FEATURES);
      } catch {
        win = null;
      }
      if (!win) {
        deps.blocked();
        return null;
      }
      const popout: Popout = {
        name, win, channel, messages: [...messages],
        root: null as unknown as HTMLElement, mirrored: open.get(name)?.mirrored ?? [], stale: false,
      };
      draw(popout);
      open.set(name, popout);
      try {
        win.focus();
      } catch {
        // Brought forward or not, it is drawn.
      }
      return win;
    },
    staleAll() {
      prune();
      for (const popout of open.values()) markStale(popout);
    },
    forget() {
      const popouts = [...open.values()];
      open.clear();
      for (const popout of popouts) {
        // Inert first, so a click already on its way drives nothing here,
        // then blanked before it's closed: a window the browser won't close
        // is still an empty one, title included, since the title names the
        // author and the channel on its own.
        popout.stale = true;
        try {
          const doc = popout.win.document;
          doc.title = "";
          doc.head.replaceChildren();
          doc.body.replaceChildren();
          doc.body.className = "";
        } catch {
          // A window taken somewhere this page can't reach; closing it below
          // is the only thing left to ask of it.
        }
        try {
          popout.win.close();
        } catch {
          // Blank and inert is what stands if the browser keeps it.
        }
      }
    },
    mirror() {
      prune();
      for (const popout of open.values()) mirrorOnto(popout);
    },
    openNames() {
      prune();
      return [...open.keys()];
    },
  };
}
