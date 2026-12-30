// The Documents search (`#1266 documents-search`, `#1767
// vibe-talk-documents-list-filename-search`): by default a LIMITED, purely
// local filter — typing narrows the already-downloaded list in place over
// file name and title (plus the key/address words the rows already carry),
// with no server round trip. The "Search text" checkbox (off by default)
// switches to full-text search of the downloaded markdown on the server,
// through #1266's documents scope (`GET /api/v1/documents/search`), which
// runs the message search's language and matching over fetched titles plus
// bodies; its status line says how far the search reached ("N fetched
// documents searched", so the bounded cache's reach is never silent), and
// its results open the reader at the match. All server words are untrusted:
// text only.

import { createListening } from "../dom/index.ts";

/** One hit of `GET /api/v1/documents/search`, as far as the list reads it. */
export interface DocumentSearchHit {
  key: string;
  title: string;
  kind: string;
  fetched_ms: number;
  title_match: boolean;
  snippet: string;
  snippet_start: number;
}

export interface DocumentsSearchDependencies {
  api(path: string, options?: { method?: string; body?: unknown }): Promise<unknown>;
  byId(id: string): HTMLElement;
  /** Open document `key` in the reader at its match of `terms`. */
  onOpen(key: string, terms: readonly string[]): unknown;
  /** Narrow the list locally to `query` (the default mode, `#1767`); no server call. */
  onFilter?(query: string): unknown;
  /** The list's channel scope (`#3417`): full text searches that channel alone, or every channel where null. */
  channelFilter?(): string | null;
  onStatus?(text: string): unknown;
  captureCredential?(): () => boolean;
}

/** The Documents search's commands. */
export interface DocumentsSearch {
  /** Run a search for `query` now (the bar's Search and Enter). */
  search(query: string): Promise<void>;
  /** The channel scope changed (`#3417`): hits found under the old one go, and words standing in full-text mode search the new one. */
  scopeChanged(): void;
  /**
   * The credential is gone (`#3469` review): the hits and their reach
   * line go, and a search still in flight says nothing when it lands.
   * The field's words and the full-text checkbox are the reader's own,
   * so both stand, as does whether the bar is open.
   */
  forget(): void;
  unmount(): void;
}

function asHits(value: unknown): { hits: DocumentSearchHit[]; searched: number; terms: string[] } {
  if (typeof value !== "object" || value === null) return { hits: [], searched: 0, terms: [] };
  const record = value as { hits?: unknown; searched?: unknown; terms?: unknown };
  const hits = Array.isArray(record.hits)
    ? record.hits.filter(
        (hit): hit is DocumentSearchHit =>
          typeof hit === "object" &&
          hit !== null &&
          typeof (hit as DocumentSearchHit).key === "string" &&
          typeof (hit as DocumentSearchHit).title === "string",
      )
    : [];
  const terms = Array.isArray(record.terms)
    ? record.terms.filter((term): term is string => typeof term === "string")
    : [];
  return { hits, searched: typeof record.searched === "number" ? record.searched : 0, terms };
}

/** Create the Documents search over the list's search elements. */
export function createDocumentsSearch(deps: DocumentsSearchDependencies): DocumentsSearch {
  const listening = createListening();
  // The hits' own listeners, apart from the controls' (`#3469` review):
  // each closure holds a hit's key, so clearing the results drops them
  // without taking the field's wiring down too.
  const drawn = createListening();
  let wired = false;
  let ticket = 0;

  function el(id: string): HTMLElement | null {
    try {
      return deps.byId(id) ?? null;
    } catch {
      return null;
    }
  }

  function render(hits: DocumentSearchHit[], searched: number, terms: readonly string[]): void {
    const note = el("docs-search-note");
    if (note) {
      note.hidden = false;
      note.textContent =
        hits.length === 0
          ? `No fetched document matches that search · ${searched} fetched document${searched === 1 ? "" : "s"} searched`
          : `${hits.length} match${hits.length === 1 ? "" : "es"} · ${searched} fetched document${searched === 1 ? "" : "s"} searched`;
    }
    const list = el("docs-search-results");
    if (!list) return;
    const rows = hits.map((hit) => {
      const item = document.createElement("li");
      const button = document.createElement("button");
      button.setAttribute("type", "button");
      button.className = "doc-search-hit";
      button.setAttribute("data-key", hit.key);
      const title = document.createElement("span");
      title.className = "doc-search-hit-title";
      title.textContent = hit.title || hit.key;
      const snippet = document.createElement("span");
      snippet.className = "doc-search-hit-snippet";
      snippet.textContent = hit.snippet.replace(/\s+/g, " ").trim();
      button.append(title, snippet);
      drawn.listen(button, "click", () => deps.onOpen(hit.key, terms));
      item.appendChild(button);
      return item;
    });
    list.replaceChildren(...rows);
  }

  async function search(query: string): Promise<void> {
    // `#3364`: edge spaces are part of the search, so only blankness is trimmed away.
    const text = query;
    if (text.trim() === "") return;
    const stands = deps.captureCredential?.() ?? (() => true);
    if (!stands()) return;
    const mine = ++ticket;
    try {
      const channel = deps.channelFilter?.() ?? null;
      const scope = channel === null ? "" : `&channel=${encodeURIComponent(channel)}`;
      const answer = await deps.api(
        `/api/v1/documents/search?q=${encodeURIComponent(text)}&limit=20${scope}`,
      );
      if (mine !== ticket || !stands()) return;
      const { hits, searched, terms } = asHits(answer);
      render(hits, searched, terms);
    } catch (error) {
      if (mine !== ticket || !stands()) return;
      deps.onStatus?.(
        `Could not search the fetched documents. ${error instanceof Error ? error.message : String(error)}`,
      );
    }
  }

  /** Whether full-text mode is on: the "Search text" checkbox, off by default. */
  function fullTextOn(): boolean {
    const box = el("docs-search-fulltext") as HTMLInputElement | null;
    return box !== null && box.checked === true;
  }

  /** Put the server hits and their reach line away (local mode shows neither). */
  function clearServerResults(): void {
    drawn.unmount();
    const note = el("docs-search-note");
    if (note) {
      note.hidden = true;
      note.textContent = "";
    }
    const list = el("docs-search-results");
    if (list) list.replaceChildren();
  }

  /** Apply the field's words as the local list filter (`#1767` default mode). */
  function applyLocal(field: HTMLInputElement | null): void {
    clearServerResults();
    deps.onFilter?.(field?.value ?? "");
  }

  function wire(): void {
    if (wired) return;
    wired = true;
    const toggle = el("docs-search-toggle");
    const bar = el("docs-search-bar");
    const field = el("docs-search-field") as HTMLInputElement | null;
    const fulltext = el("docs-search-fulltext") as HTMLInputElement | null;
    const go = el("docs-search-go");
    if (toggle && bar) {
      listening.listen(toggle, "click", () => {
        const open = bar.hidden;
        bar.hidden = !open;
        toggle.setAttribute("aria-expanded", String(open));
        if (open && field && typeof field.focus === "function") field.focus();
      });
    }
    if (go && field) {
      listening.listen(go, "click", () => {
        if (fullTextOn()) void search(field.value ?? "");
        else applyLocal(field);
      });
    }
    if (field) {
      // As-you-type is the local filter's whole point; the server search
      // stays on Enter/Search so it never fires per keystroke.
      listening.listen(field, "input", () => {
        if (!fullTextOn()) applyLocal(field);
      });
      listening.listen(field, "keydown", (event: KeyboardEvent) => {
        if (event.key === "Enter" && !event.isComposing) {
          event.preventDefault();
          if (fullTextOn()) void search(field.value ?? "");
          else applyLocal(field);
        }
      });
    }
    if (fulltext && field) {
      listening.listen(fulltext, "change", () => {
        if (fullTextOn()) {
          // Full text takes over: the whole list returns, and words already
          // typed search the downloaded text at once.
          deps.onFilter?.("");
          const words = field.value ?? "";
          if (words.trim() !== "") void search(words);
          else clearServerResults();
        } else {
          applyLocal(field);
        }
      });
    }
  }

  wire();
  return {
    search,
    scopeChanged(): void {
      // A search still in flight is the old scope's, as its hits are.
      ticket += 1;
      clearServerResults();
      if (!fullTextOn()) return;
      const words = (el("docs-search-field") as HTMLInputElement | null)?.value ?? "";
      if (words.trim() !== "") void search(words);
    },
    forget(): void {
      // The ticket moves first: a late answer, stale error included,
      // then finds itself another search's and neither draws nor says
      // "Could not search" over the cleared view.
      ticket += 1;
      clearServerResults();
    },
    unmount(): void {
      wired = false;
      drawn.unmount();
      listening.unmount();
    },
  };
}
