// Settings > Labels (`#1825 vibe-talk-hashtag-labels`): browse and search every
// hashtag label in the loaded history, combine spellings into groups, and jump
// to the filtered view. Counts are the server's held copy only — the list says
// "in loaded history", never all-time (coordb amendment). Checkbox selection
// persists across filter changes (owner thread 167), because combining means
// search, check, search again, check.

/** One label row as `GET /api/v1/labels` serves it. */
export interface LabelRow {
  readonly name: string;
  readonly count: number;
  readonly group_id?: number | null;
}

/** One label group as the API serves it. */
export interface LabelGroupRow {
  readonly id: number;
  readonly display: string;
  readonly spellings: readonly string[];
}

/** What the labels browser asks of the page. */
export interface LabelsDependencies {
  lookup(id: string): HTMLElement;
  request(path: string, options: { method: string; body?: unknown }): Promise<unknown>;
  captureCredential?(): () => boolean;
  /** Open the search filtered to one label NAME, `#kvm` or `merge queue` (and leave Settings). */
  openLabel(label: string): void;
  guard(run: () => Promise<unknown>): () => void;
}

/** One row of the search bar's Labels drop-down (`#1853`): a plain label or
 * a whole group under its display, most used first in `dropdownEntries`. */
export interface LabelDropdownEntry {
  readonly name: string;
  readonly count: number;
  readonly grouped: boolean;
  readonly spellings: readonly string[];
  /** `#2279`: a plain label (a name without `#`, added from a message menu). */
  readonly plain?: boolean;
}

/** The labels browser's commands. */
export interface LabelsView {
  /** (Re)read the labels from the server and draw the list. */
  refresh(): Promise<void>;
  /** Every spelling a label slug may mean (its whole group), for search. */
  expand(slug: string): string[];
  /** The drop-down's rows (`#1853`): groups collapsed as `entries` collapses
   * them, most used first (A–Z on ties), spellings kept for filtering. */
  dropdownEntries(): LabelDropdownEntry[];
  /**
   * The credential is gone (`#3469` review): the labels, groups and counts go
   * whole, in memory and in the hidden list, with the checked spellings and
   * an editor dialog that names them. A read already on the wire draws and
   * says nothing, and a group write still in flight doesn't read the list
   * again behind itself. The sort and the reader's own filter words are
   * theirs and stand; the drop-down and the picker draw from here, so this
   * is what leaves them nothing to draw.
   */
  forget(): void;
}

/** Mount the browser: first read at once, then on `refresh`. */
export function mountLabels(deps: LabelsDependencies): LabelsView {
  let labels: LabelRow[] = [];
  /** `#2279`: the plain labels (names without `#`), never grouped. */
  let plain: LabelRow[] = [];
  let groups: LabelGroupRow[] = [];
  let sortByCount = true;
  /** Checked spellings. Module state, so filtering never clears it. */
  const checked = new Set<string>();
  /** The group the dialog edits, or null when combining fresh. */
  let editing: number | null = null;
  // Which credential's labels these are (`#3469` review): the central client
  // discards an answer that was on the wire, but a group write's own re-read
  // hadn't gone out yet and would go out fresh under the next token. Every
  // run captures this and checks it after each answer; the forget moves it
  // before it clears anything.
  let generation = 0;
  const capture = (): (() => boolean) => deps.captureCredential?.() ?? (() => true);

  const el = (id: string): HTMLElement => deps.lookup(id);
  const input = (id: string): HTMLInputElement => deps.lookup(id) as HTMLInputElement;

  /** One list entry: a plain spelling, or a whole group under its display. */
  interface Entry {
    name: string;
    count: number;
    group?: LabelGroupRow;
    /** `#2279`: a plain label, shown and searched without `#`. */
    plain?: boolean;
  }

  /** The entry's label name as the page names labels: `#kvm`, or a plain name. */
  const nameOf = (entry: Entry): string => (entry.plain ? entry.name : `#${entry.name}`);

  function entries(): Entry[] {
    const grouped = new Set(groups.flatMap((group) => group.spellings as string[]));
    const out: Entry[] = [];
    for (const group of groups) {
      const count = labels
        .filter((row) => (group.spellings as string[]).includes(row.name))
        .reduce((sum, row) => sum + row.count, 0);
      out.push({ name: group.display, count, group });
    }
    for (const row of labels) {
      if (!grouped.has(row.name)) out.push({ name: row.name, count: row.count });
    }
    for (const row of plain) out.push({ name: row.name, count: row.count, plain: true });
    return out;
  }

  function draw(): void {
    const filter = input("labels-filter").value.trim().toLowerCase();
    const shown = entries()
      .filter((entry) =>
        filter === "" || entry.name.includes(filter) ||
        entry.group?.spellings.some((spelling) => spelling.includes(filter)))
      .sort((a, b) =>
        sortByCount ? b.count - a.count || a.name.localeCompare(b.name) : a.name.localeCompare(b.name),
      );
    const list = el("labels-list");
    list.replaceChildren(
      ...shown.map((entry) => {
        const item = document.createElement("li");
        item.className = "label-row";
        const box = document.createElement("input");
        box.type = "checkbox";
        box.checked = !entry.plain && checked.has(entry.name);
        box.disabled = entry.group !== undefined || entry.plain === true;
        box.title = entry.group
          ? `#${entry.name} is grouped; edit the group to change it`
          : entry.plain ? `${entry.name} has no # and is not grouped` : "";
        box.setAttribute("aria-label", `Select ${nameOf(entry)} to combine`);
        box.addEventListener("change", () => {
          if (box.checked) checked.add(entry.name);
          else checked.delete(entry.name);
          drawCombine();
        });
        const name = document.createElement("button");
        name.type = "button";
        name.className = "label-name";
        name.textContent = nameOf(entry);
        name.title = entry.group
          ? `Show only #${entry.name} (spellings: ${entry.group.spellings.join(", ")})`
          : `Show only ${nameOf(entry)}`;
        name.addEventListener("click", () => deps.openLabel(nameOf(entry)));
        const count = document.createElement("span");
        count.className = "label-count";
        count.textContent = `${entry.count} in loaded history`;
        item.append(box, name, count);
        if (entry.group) {
          const marker = document.createElement("button");
          marker.type = "button";
          marker.className = "label-group-marker";
          marker.textContent = "(G)";
          marker.title = `Group "${entry.group.display}": ${entry.group.spellings.join(", ")} — edit it`;
          marker.setAttribute("aria-label", `Edit the label group ${entry.group.display}`);
          marker.addEventListener("click", () => openDialog(entry.group));
          item.append(marker);
        }
        return item;
      }),
    );
    el("labels-state").textContent =
      labels.length + plain.length === 0
        ? "No labels in the loaded history yet. Type one, like #kvm, at the end of a message, or add one from a message's ⋯ menu. #pinned is reserved for the built-in Pinned label and never becomes a hashtag label."
        : `${labels.length + plain.length} label${labels.length + plain.length === 1 ? "" : "s"} in the loaded history. Tick # spellings that mean the same thing, then Combine.`;
    drawCombine();
  }

  function drawCombine(): void {
    const button = input("labels-combine");
    button.textContent = `Combine (${checked.size})`;
    button.disabled = checked.size < 2 && editing === null;
  }

  /** Open the dialog: fresh combine from the checks, or `group` to edit it. */
  function openDialog(group?: LabelGroupRow): void {
    editing = group ? group.id : null;
    const picked = group
      ? [...group.spellings]
      : [...checked].sort(
          (a, b) =>
            (labels.find((row) => row.name === b)?.count || 0) -
            (labels.find((row) => row.name === a)?.count || 0),
        );
    // The name starts as the most-occurring variant (owner thread 167).
    input("label-group-name").value = group
      ? group.display
      : picked[0] || "";
    (el("label-group-spellings") as HTMLTextAreaElement).value = picked.join("\n");
    el("label-group-title").textContent = group ? `Edit group "${group.display}"` : "Combine labels";
    (el("label-group-dissolve") as HTMLElement).hidden = !group;
    el("label-group-state").textContent = "";
    el("label-group-dialog").hidden = false;
  }

  function closeDialog(): void {
    el("label-group-dialog").hidden = true;
    editing = null;
  }

  async function save(): Promise<void> {
    const stands = capture();
    if (!stands()) return;
    const mine = generation;
    const display = input("label-group-name").value.trim().toLowerCase();
    const spellings = (el("label-group-spellings") as HTMLTextAreaElement).value
      .split("\n")
      .map((line) => line.trim().replace(/^#/, "").toLowerCase())
      .filter(Boolean);
    try {
      const answer = (await deps.request(
        editing === null ? "/api/v1/label-groups" : `/api/v1/label-groups/${editing}`,
        { method: editing === null ? "POST" : "PUT", body: { display, spellings } },
      )) as { groups?: LabelGroupRow[] };
      if ((mine !== generation || !stands())) return;
      groups = answer.groups || [];
      checked.clear();
      closeDialog();
      await refresh();
    } catch (error) {
      if ((mine !== generation || !stands())) return;
      const refusal = error as { detail?: string; message?: string };
      el("label-group-state").textContent =
        refusal.detail || refusal.message || "The server did not answer.";
    }
  }

  async function dissolve(): Promise<void> {
    if (editing === null) return;
    const stands = capture();
    if (!stands()) return;
    const mine = generation;
    try {
      const answer = (await deps.request(`/api/v1/label-groups/${editing}`, {
        method: "DELETE",
      })) as { groups?: LabelGroupRow[] };
      if ((mine !== generation || !stands())) return;
      groups = answer.groups || [];
      closeDialog();
      await refresh();
    } catch (error) {
      if ((mine !== generation || !stands())) return;
      const refusal = error as { detail?: string; message?: string };
      el("label-group-state").textContent =
        refusal.detail || refusal.message || "The server did not answer.";
    }
  }

  async function refresh(): Promise<void> {
    const stands = capture();
    if (!stands()) return;
    const mine = generation;
    try {
      const answer = (await deps.request("/api/v1/labels", { method: "GET" })) as {
        labels?: LabelRow[];
        plain?: LabelRow[];
        groups?: LabelGroupRow[];
      };
      if ((mine !== generation || !stands())) return;
      const { labels: rows, groups: held } = answer;
      labels = rows || [];
      plain = answer.plain || [];
      groups = held || [];
      draw();
    } catch {
      // A superseded credential's refusal isn't a fact about this server.
      if ((mine !== generation || !stands())) return;
      el("labels-state").textContent = "Labels could not be read from this server.";
    }
  }

  input("labels-filter").addEventListener("input", draw);
  input("labels-sort").addEventListener("click", () => {
    sortByCount = !sortByCount;
    const button = input("labels-sort");
    button.textContent = sortByCount ? "Sort: most used" : "Sort: A–Z";
    button.setAttribute("aria-pressed", String(!sortByCount));
    draw();
  });
  input("labels-combine").addEventListener("click", () => openDialog());
  input("label-group-save").addEventListener("click", deps.guard(save));
  input("label-group-dissolve").addEventListener("click", deps.guard(dissolve));
  input("label-group-close").addEventListener("click", closeDialog);
  // No read at mount: the page boots signed out, and a labels read then is a
  // refused request other walks count. Settings refreshes on show instead.

  return {
    refresh,
    dropdownEntries(): LabelDropdownEntry[] {
      // The built-in Pinned label is never a row here (`#1853`): the
      // drop-down draws it itself from the pin set, and the extractor
      // reserves the slug, so no served row can be named `pinned`.
      return entries()
        .filter((entry) => entry.name !== "pinned")
        .map((entry) => ({
          name: entry.name,
          count: entry.count,
          grouped: entry.group !== undefined,
          spellings: entry.group ? [...entry.group.spellings] : [entry.name],
          ...(entry.plain ? { plain: true } : {}),
        }))
        .sort((a, b) => b.count - a.count || a.name.localeCompare(b.name));
    },
    expand(slug: string): string[] {
      const group = groups.find(
        (held) => held.display === slug || held.spellings.includes(slug),
      );
      return group ? [...group.spellings] : [slug];
    },
    forget(): void {
      generation += 1;
      labels = [];
      plain = [];
      groups = [];
      checked.clear();
      // The dialog is blanked, not only hidden (`#3469` review): `closeDialog`
      // keeps the group's name in its title and every spelling in the box,
      // and an unsaved edit there can't be told from the server's copy it
      // started as, so the edit goes with it.
      closeDialog();
      input("label-group-name").value = "";
      (el("label-group-spellings") as HTMLTextAreaElement).value = "";
      el("label-group-title").textContent = "";
      el("label-group-state").textContent = "";
      el("label-group-dissolve").hidden = true;
      // Drawn empty whichever screen stands, which also puts Combine back to
      // nothing checked; the reader's filter words and sort are untouched.
      draw();
    },
  };
}
