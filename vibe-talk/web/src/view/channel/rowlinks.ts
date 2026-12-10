// The links in what is on screen, whose messages, and the kinds of link (`#624
// voice-page-modularity`, moved from the legacy script into view/channel): a row's links shown
// in place of its text under Links, the author filter's choice and sentences, and the kind
// buttons under Links. Why each behaves as it does is told where the legacy script held them.
// The kinds kept on the device stay present/rows' owner, instantiated by the page and handed in;
// `authorChoosing` and the kinds' `hidden` keep their names for their other consumers.

import type { Message } from "../../contract/index.ts";
import { linkKind, linksIn } from "../../foundation/index.ts";
import {
  AUTHOR_FILTERS, LINK_KINDS, authorEmptyWords, hiddenKindWords, linkKindCountText, nextAuthorFilter,
} from "../../present/rows/index.ts";
import { createAuthorFilter } from "./authorfilter.ts";
import type { AuthorFilter } from "./authorfilter.ts";

/** One link a row holds, with the kind its address is. */
interface RowLink {
  href: string;
  name: string;
  kind: string;
}

/** A row carrying its drawn links. */
type LinkRow = HTMLElement & {
  messages?: Message[];
  linkText?: string;
  linkView?: {
    key: string; links: RowLink[]; hidden: ReadonlySet<string> | null; mode: string | null;
    count: number; node: HTMLElement | null;
  } | null;
};

/** The kinds turned off and whether links are written as addresses (present/rows owns them). */
export interface LinkKindsLike {
  hidden(): ReadonlySet<string>;
  raw(): boolean;
  setShown(kind: string, shown: boolean): void;
  setRaw(on: boolean): void;
}

/** What the row links ask of the page. */
export interface RowLinksDependencies {
  readonly linkKinds: LinkKindsLike;
  byId(id: string): HTMLElement;
  messageLinks(message: Message): Array<{ href: string; name: string }>;
  renderedHtmlOf(message: Message): string;
  rawTextOf(message: Message): string;
  searchOpen(): boolean;
  linksOn(): boolean;
  setLinks(on: boolean): void;
  linksUrlsOnly?(): boolean;
  setLinksUrlsOnly?(on: boolean): void;
  linksIncludeText?(): boolean;
  setLinksIncludeText?(on: boolean): void;
  view(): string;
  currentChannelId(): string | null;
  selectionView(): string;
  selectionThreadId(): string;
  keepingFilterPlace<T>(fn: () => T): T;
  liftingHideRead<T>(fn: () => T): T;
  renderScrollTools(): void;
  inOtherColumn(fn: () => void): void;
  requestVisibleSummaries(): void;
  hidingRead(): boolean;
  ownReadOn(): boolean;
}

/** The row links' commands and questions. */
export interface RowLinks {
  readonly authorFilters: AuthorFilter;
  showRowLinks(row: Element): number;
  /** `#2507`: how many links `showRowLinks` would show on `row`, drawing nothing. */
  shownLinkCount(row: Element): number;
  takeDownRowLinks(row: Element): number;
  heldLinks(row: Element): RowLink[];
  /** Every link a row holds, kinds and all, drawn or not (`#211 link-filter`). */
  linksOf(row: Element): RowLink[];
  linksMenuOpen(): boolean;
  setLinksMenuOpen(open: boolean): void;
  setLinksUrlsOnly(on: boolean): void;
  setLinksIncludeText(on: boolean): void;
  showingLinks(row: Element): boolean;
  filterPlace(): string;
  setLinksOnly(on: boolean): void;
  authorChoosing(): string;
  setAuthorFilter(mode: string): void;
  cycleAuthorFilter(): void;
  authorEmptySentence(author: string, searching: boolean, pinned: boolean): string;
  setLinkKindShown(kind: string, shown: boolean): void;
  setLinksRaw(on: boolean): void;
  renderLinkKinds(): void;
  renderLinkKindCounts(kinds: Map<string, number>): void;
  hiddenKindNames(counts: Map<string, number>): string;
}

/** No Links view drawn, everyone chosen. */
export function createRowLinks(deps: RowLinksDependencies): RowLinks {
  const el = deps.byId;
  const linkKinds = deps.linkKinds;

  function rowLinkParts(row: LinkRow): Array<Array<{ href: string; name: string }>> {
    if (row.messages) return row.messages.map((m) => deps.messageLinks(m));
    return typeof row.linkText === "string" ? [linksIn(row.linkText) as Array<{ href: string; name: string }>] : [];
  }

  function rowLinkKey(row: LinkRow): string {
    if (row.messages) return row.messages.map((m) => deps.renderedHtmlOf(m) || deps.rawTextOf(m)).join("\u0000");
    return typeof row.linkText === "string" ? row.linkText : "";
  }

  function rowLinks(row: LinkRow): RowLink[] {
    const byAddress = new Map<string, RowLink>();
    for (const link of rowLinkParts(row).flat()) {
      const held = byAddress.get(link.href);
      if (!held) {
        byAddress.set(link.href, { ...link, kind: linkKind(link.href) as string });
      } else if (held.name === held.href) {
        held.name = link.name;
      }
    }
    return [...byAddress.values()];
  }

  // `mode` is "urls" (the raw addresses), "urls-text" (each display name that is not the
  // address, then the address), or the older name/raw listing a direct caller still gets.
  function linkList(links: RowLink[], mode: string): HTMLElement {
    const list = document.createElement("div");
    list.className = "row-links";
    if (mode !== "names") list.setAttribute("data-raw", "");
    for (const link of links) {
      const anchor = document.createElement("a");
      anchor.className = "row-link";
      if (mode === "names") anchor.textContent = link.name;
      else {
        if (mode === "urls-text" && link.name !== link.href) {
          const words = document.createElement("span");
          words.className = "row-link-name";
          words.textContent = link.name;
          anchor.append(words, document.createTextNode(" — "));
        }
        rawAddressInto(anchor, link.href);
      }
      anchor.setAttribute("href", link.href);
      anchor.setAttribute("target", "_blank");
      anchor.setAttribute("rel", "noopener noreferrer");
      anchor.setAttribute("title", link.href);
      list.append(anchor);
    }
    return list;
  }

  function rawAddressInto(anchor: HTMLElement, href: string): void {
    for (const part of (href.match(/[^/?&#=]*[/?&#=]?/g) || []).filter(Boolean)) {
      if (anchor.firstChild) anchor.append(document.createElement("wbr"));
      anchor.append(document.createTextNode(part));
    }
  }

  function placeAfterBody(row: LinkRow, node: Node): void {
    const kids = [...row.children];
    const body = kids.find((kid) =>
      String((kid as HTMLElement).className || "").split(/\s+/).some((word) => word === "body" || word === "msg-text"));
    if (!body) {
      row.append(node);
      return;
    }
    row.replaceChildren(...kids.flatMap((kid) => (kid === body ? [kid, node] : [kid])));
  }

  function showRowLinks(row: Element): number {
    const linkRow = row as LinkRow;
    const key = rowLinkKey(linkRow);
    let drawn = linkRow.linkView;
    if (!drawn || drawn.key !== key) {
      if (drawn && drawn.node && drawn.node.parentNode === linkRow) linkRow.removeChild(drawn.node);
      drawn = { key, links: rowLinks(linkRow), hidden: null, mode: null, count: 0, node: null };
      linkRow.linkView = drawn;
    }
    const mode = deps.linksUrlsOnly?.() ? (deps.linksIncludeText?.() ? "urls-text" : "urls") : linkKinds.raw() ? "raw" : "names";
    if (drawn.hidden !== linkKinds.hidden() || drawn.mode !== mode) {
      if (drawn.node && drawn.node.parentNode === linkRow) linkRow.removeChild(drawn.node);
      const shown = drawn.links.filter((link) => !linkKinds.hidden().has(link.kind));
      drawn.hidden = linkKinds.hidden();
      drawn.mode = mode;
      drawn.count = shown.length;
      drawn.node = shown.length > 0 ? linkList(shown, mode) : null;
    }
    if (drawn.node && drawn.node.parentNode !== linkRow) placeAfterBody(linkRow, drawn.node);
    if (drawn.count > 0) linkRow.setAttribute("data-links-view", "true");
    else linkRow.removeAttribute("data-links-view");
    return drawn.count;
  }

  /**
   * `#2507`: the count `showRowLinks` answers for `row` — its links of the kinds not hidden — with
   * nothing drawn on it: a server search's far card is judged by the Links filter as a loaded row is,
   * before it is placed, and placing it must not draw a link list a card does not carry.
   */
  function shownLinkCount(row: Element): number {
    const hidden = linkKinds.hidden();
    // Counted once per row and set of hidden kinds (review F11): a far card is judged on every recount
    // of the server's hits, and reading its links renders its body.
    const linkRow = row as LinkRow & { linkCount?: { hidden: unknown; count: number } };
    if (linkRow.linkCount && linkRow.linkCount.hidden === hidden) return linkRow.linkCount.count;
    const count = rowLinks(linkRow).filter((link) => !hidden.has(link.kind)).length;
    linkRow.linkCount = { hidden, count };
    return count;
  }

  function takeDownRowLinks(row: Element): number {
    const linkRow = row as LinkRow;
    if (linkRow.linkView) {
      if (linkRow.linkView.node && linkRow.linkView.node.parentNode === linkRow) linkRow.removeChild(linkRow.linkView.node);
      linkRow.linkView = null;
    }
    if (linkRow.hasAttribute("data-links-view")) linkRow.removeAttribute("data-links-view");
    return 0;
  }

  const showingLinks = (row: Element): boolean => row.getAttribute("data-links-view") === "true";
  const heldLinks = (row: Element): RowLink[] => ((row as LinkRow).linkView ? (row as LinkRow).linkView?.links as RowLink[] : []);
  const linksOf = (row: Element): RowLink[] => (row as LinkRow).linkView?.key === rowLinkKey(row as LinkRow)
    ? (row as LinkRow).linkView!.links : rowLinks(row as LinkRow);
  /** Whether the Links menu stands open: opened by turning Links on, put away on its own. */
  let menuOpen = false;

  const filterPlace = (): string =>
    [deps.view(), deps.currentChannelId(), deps.selectionView(), deps.selectionThreadId() || ""].join("\u0000");

  function setLinksOnly(on: boolean): void {
    if (on === deps.linksOn()) return;
    menuOpen = on;
    deps.keepingFilterPlace(() => deps.liftingHideRead(() => {
      deps.setLinks(on);
      el("links-filter").setAttribute("aria-pressed", on ? "true" : "false");
      renderLinkKinds();
      deps.renderScrollTools();
      deps.inOtherColumn(deps.renderScrollTools);
    }));
    deps.requestVisibleSummaries();
  }

  const authorFilters: AuthorFilter = createAuthorFilter({
    lookup: (id: string) => el(id),
    searchOpen: () => deps.searchOpen(),
  } as never);

  const authorChoosing = (): string => authorFilters.inForce() as string;

  function setAuthorFilter(mode: string): void {
    const next = (AUTHOR_FILTERS as readonly string[]).includes(mode) ? mode : "everyone";
    if (next === authorFilters.chosen()) return;
    deps.keepingFilterPlace(() => deps.liftingHideRead(() => {
      authorFilters.set(next as never);
      deps.renderScrollTools();
      deps.inOtherColumn(deps.renderScrollTools);
    }));
    deps.requestVisibleSummaries();
  }

  function cycleAuthorFilter(): void {
    setAuthorFilter(nextAuthorFilter(authorFilters.chosen() as never) as string);
    authorFilters.showChip();
  }

  function authorEmptySentence(author: string, searching: boolean, pinned: boolean): string {
    return authorEmptyWords(author as never, searching, pinned, () => deps.view() === "discord" && deps.hidingRead() && deps.ownReadOn()) as string;
  }

  function setLinkKindShown(kind: string, shown: boolean): void {
    deps.keepingFilterPlace(() => {
      linkKinds.setShown(kind, shown);
      renderLinkKinds();
      deps.renderScrollTools();
      deps.inOtherColumn(deps.renderScrollTools);
    });
  }

  function setLinksMenuOpen(open: boolean): void {
    menuOpen = open && deps.linksOn();
    renderLinkKinds();
  }

  function redrawLinks(change: () => void): void {
    deps.keepingFilterPlace(() => {
      change();
      renderLinkKinds();
      deps.renderScrollTools();
      deps.inOtherColumn(deps.renderScrollTools);
    });
  }

  function setLinksUrlsOnly(on: boolean): void {
    redrawLinks(() => deps.setLinksUrlsOnly?.(on));
  }

  function setLinksIncludeText(on: boolean): void {
    redrawLinks(() => deps.setLinksIncludeText?.(on));
  }

  function setLinksRaw(on: boolean): void {
    deps.keepingFilterPlace(() => {
      linkKinds.setRaw(on);
      renderLinkKinds();
      deps.renderScrollTools();
      deps.inOtherColumn(deps.renderScrollTools);
    });
  }

  /**
   * Stand the kinds row under Links' own middle, measured: centred on Links
   * where the row fits centred inside the bar, aligned to the bar end it
   * would cross where it does not. The bar's buttons wrap to a second row at
   * narrow widths and the cluster right of Links changes with them (the goto
   * button beside the glass, `#2927`), which no one CSS formula tracks: at
   * the narrowest widths Links stands far enough left that a centred row
   * would run off the screen's left edge.
   */
  function placeLinkKinds(): void {
    const row = el("link-kinds");
    const links = el("links-filter");
    if (row.hidden || links.hidden) return;
    const bar = el("search-float").getBoundingClientRect();
    const at = links.getBoundingClientRect();
    const width = row.getBoundingClientRect().width;
    if (!bar.width || !at.width || !width) return;
    const centredRight = bar.right - (at.left + at.right) / 2 - width / 2;
    const right = Math.min(Math.max(centredRight, 0), Math.max(0, bar.width - width));
    row.style.right = `${right}px`;
    row.style.transform = "none";
  }

  function renderLinkKinds(): void {
    const up = deps.linksOn() && menuOpen && !el("links-filter").hidden;
    el("link-kinds").hidden = !up;
    el("links-filter").setAttribute("aria-expanded", up ? "true" : "false");
    if (up) el("screen-main").setAttribute("data-link-kinds", "");
    else el("screen-main").removeAttribute("data-link-kinds");
    const urlsOnly = Boolean(deps.linksUrlsOnly?.());
    const urls = el("links-urls-only") as HTMLInputElement;
    const text = el("links-include-text") as HTMLInputElement;
    urls.checked = urlsOnly;
    text.checked = Boolean(deps.linksIncludeText?.());
    text.disabled = !urlsOnly;
    el("link-kind-chips").hidden = !urlsOnly;
    placeLinkKinds();
    for (const { kind, chip } of LINK_KINDS) {
      el(chip).setAttribute("aria-pressed", linkKinds.hidden().has(kind) ? "false" : "true");
    }
  }

  function renderLinkKindCounts(kinds: Map<string, number>): void {
    for (const { kind, chip } of LINK_KINDS) {
      el(`${chip}-count`).textContent = linkKindCountText(kinds.get(kind) || 0) as string;
    }
    // The counts widen their chips: the row stands again at its new width.
    placeLinkKinds();
  }

  function hiddenKindNames(counts: Map<string, number>): string {
    return hiddenKindWords(linkKinds.hidden(), counts as never) as string;
  }

  // The bar wraps and unwraps as the width changes: the kinds row follows
  // Links' measured middle through it (`placeLinkKinds`).
  if (typeof ResizeObserver === "function") {
    new ResizeObserver(() => placeLinkKinds()).observe(el("search-float"));
  }

  return {
    authorFilters, showRowLinks, shownLinkCount, takeDownRowLinks, heldLinks, showingLinks, filterPlace,
    setLinksOnly, authorChoosing, setAuthorFilter, cycleAuthorFilter, authorEmptySentence,
    setLinkKindShown, setLinksRaw, renderLinkKinds, renderLinkKindCounts, hiddenKindNames,
    linksOf, linksMenuOpen: () => menuOpen, setLinksMenuOpen, setLinksUrlsOnly, setLinksIncludeText,
  };
}
