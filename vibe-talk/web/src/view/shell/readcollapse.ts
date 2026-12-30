// Shift+E, read and collapse (`#295 shift-e-read-collapse`, `#300 reply-marks-read`, `#370 shift-e-undo-marker`;
// `#624 voice-page-modularity`, moved from the legacy script into view/shell for the plan's step 17): the selected
// message marked read and folded, and the chat service's own read marker moved through it where it can be. Marking
// Done, the service's marker, folding and the words the status line says are the page's.

/** The row a key acts on: its pane and row, and whether the key was taken even with no row to act on. */
export interface CollapsedRow<Pane> {
  readonly pane: Pane | null;
  readonly row: HTMLElement | null;
  readonly took: boolean;
}

export interface ReadCollapseDependencies<Pane, Mark> {
  /** The row a key acts on from `target`. */
  rowForAct(target: HTMLElement): CollapsedRow<Pane>;
  /** The message ids `row` stands for. */
  idsOf(row: HTMLElement): string[];
  /** Run `act`, a failure said on the error line and ending nothing else. */
  runQuietly(act: () => Promise<void>): void;
  /** The channel on screen. */
  channelId(): string;
  /** Fold `row` of `pane` for Shift+E, the reader's place kept; whether it is folded now. */
  foldForRead(pane: Pane, row: HTMLElement): boolean;
  /** Whether the message `id` is Done. */
  isDone(id: string): boolean;
  /** Mark the messages `ids` of `row` Done; a failure rejects. */
  markRowDone(ids: string[], row: HTMLElement): Promise<unknown>;
  /** Whether the Done of the messages `ids` is saved, waiting while it is on its way; false once it failed or was undone. */
  doneSaved(ids: string[]): Promise<boolean>;
  /** The thread message `id` of `row` stands in, by the row's own messages, or null. */
  threadOfRow(row: HTMLElement, id: string): string | null;
  /** Ask the server to move the chat service's read marker of `channel` through the message `id`, which stands in `threadId`. */
  markReadInService(channel: string, id: string, threadId: string | null, stands: () => boolean): Promise<Mark>;
  /** Capture the credential an act belongs to (`#3469` fold); required. */
  captureCredential(): () => boolean;
  /** What the status line says of the service's `mark` for a message that was Done already; `also` follows it. */
  doneReadWords(mark: Mark, also: string): string;
  /** What the status line says of the service's `mark` for a message Shift+E marked Done; `also` follows it. */
  serviceReadWords(mark: Mark, also: string): string;
  /** What the status line says the moment Shift+E is pressed, nothing answered yet; `also` follows it. */
  localReadWords(wasDone: boolean, also: string): string;
  /** Say `text` on the status line. */
  setStatus(text: string): void;
  /** Whether the status line is up and still says `text`, nothing said over it since. */
  statusSays(text: string): boolean;
  /** Take the status line away. */
  dismissStatus(): void;
}

/** Shift+E. */
export interface ReadCollapse<Pane> {
  /**
   * Shift+E: read and collapse (`#295 shift-e-read-collapse`). The owner's idiom for "dealt with, and
   * give me the room back": the selected message marked read — Done, as its Done button and e mark it,
   * and in the chat service too where it can be, as a sent reply marks what it answers — and folded, as
   * its fold control folds it (`readAndCollapse`). In a thread, or in the right column, the message
   * selected there. Only ever a mark: a message already Done stays Done and is folded all the same. The
   * selection stays on the message, and the list does not move under the reader (`foldForRead`). The
   * read modes treat it as any Done: under Fold read a message that joins a run of read messages
   * leaves the selection on the run's line, and under Hide read it goes, the selection to the next row.
   *
   * IT USED TO BE DONE THROUGH HERE (`#202 read-through-here`): every message above as well, which one
   * press by accident turned into a read history lost, and Undo once saved it. That act now has no key
   * at all; it is the ⋯ menu's Through here alone, with its Undo.
   */
  readCollapseFromKeyboard(target: HTMLElement): boolean;
  /**
   * Shift+E's act on `row`: folded first, while it is the row on screen, then marked read. The fold is
   * recorded by message id (`setFolded`), so the row a Done redraws is drawn folded too.
   *
   * Marked read as a sent reply marks what it answers (`#300 reply-marks-read`): Done (`markRowDone`),
   * and once the server has that Done, the chat service's own read marker moved through the row's
   * newest message, where its provider lets the server move it and the marker covers no more than the
   * channel (`markReadInService`) — forward only and asked once, by the server's floor. A Done that
   * fails asks the service nothing: the failure is said, and the row is unread again.
   *
   * A MESSAGE ALREADY DONE is not marked Done again, nor put back: Shift+E is only ever a mark. Its
   * chat service's half is still asked, the same `after_reply` mark, because the Done may have come
   * from `e`, the Done button or a swipe, which leave the service's marker where it was, or from an
   * earlier Shift+E whose service refused it for a while. Where the server has marked that message or a
   * later one already — a reply, Through here, an earlier Shift+E — its floor answers `already_marked`
   * or `behind` and asks the service nothing (src/reply_read.rs), so pressing it again costs the
   * service no read of its marker.
   *
   * DONE HERE IS NOT YET SAVED while its write is on its way: a message is drawn Done the moment it is
   * marked. Shift+E pressed again meanwhile, or after `e` or the Done button, waits for that Done to be
   * saved before it asks the service anything, and asks, and says, nothing once it has failed
   * (`doneSaved`): the service's marker cannot be moved back, and the failure is said by the act it
   * failed for. Its own Done is looked at the same way once saved (`#370 shift-e-undo-marker`, as a
   * sent reply's is since `#327 done-races-remaining`): an Undo pressed while it was on its way, the
   * Undo itself saved, leaves the service unasked for a message put back.
   *
   * NOTHING ON THE KEY WAITS FOR THE NETWORK (`#892 voice-page-optimistic-done`). The owner: "Shouldn't that
   * be a completely local operation with no network round trip?" The fold, the Done mark and the status line
   * are drawn in the key's own task, the same frame: the status line says at once that the message was
   * marked read here, and collapsed (`localReadWords`). The server's Done and the service's marker follow
   * behind it. Once the service has answered, the line says where the message was marked — only while it
   * still says what the key said, nothing said over it since and not yet taken away (`statusSays`), and
   * nothing over another channel the reader has gone to meanwhile. Until #892, the line waited for both
   * round trips, and said "Saving" until then.
   */
  readAndCollapse(pane: Pane, row: HTMLElement, ids: string[]): Promise<void>;
}

export function createReadCollapse<Pane, Mark>(deps: ReadCollapseDependencies<Pane, Mark>): ReadCollapse<Pane> {
  async function readAndCollapse(pane: Pane, row: HTMLElement, ids: string[]): Promise<void> {
    // One capture for the fold's Done and the service marker behind it. A
    // dead one still folds infrastructure below, since the reader's hand
    // isn't refused the room back; it simply marks nothing.
    const stands = deps.captureCredential();
    const channel = String(deps.channelId());
    const id = ids[ids.length - 1] as string;
    // Captured from the row itself, before the fold and before any await (`#3470
    // vibe-talk-system-messages`). The Done's write can outlast the row, the column and
    // the channel, and the working column's lists never reliably held a right-column
    // row or its cards in the first place.
    const threadId = deps.threadOfRow(row, id);
    const folded = deps.foldForRead(pane, row);
    // `#3469 system-messages-page`: Shift+E folds infrastructure and stops
    // there, in its own words. The reader's hand isn't refused the room back,
    // but there's no Done to save and no automatic upstream mark to ask for —
    // and letting the central filter decide would leave `doneSaved` answering
    // false, so the key would silently unsay a collapse it had just made.
    // "In Slack only" in the ⋯ menu stays, since that's an explicit mark.
    if (row.getAttribute("data-system") === "true") {
      deps.setStatus(folded
        ? "Collapsed. System messages carry no read state, so nothing was marked."
        : "System messages carry no read state, so nothing was marked.");
      return;
    }
    if (!stands()) return;
    const wasDone = ids.every((id) => deps.isDone(id));
    // Marked Done here and drawn so before this returns; only its write is still on its way.
    const marking = wasDone ? null : deps.markRowDone(ids, row);
    const also = folded ? ", and collapsed" : "";
    const said = deps.localReadWords(wasDone, also);
    deps.setStatus(said);
    // A Done that failed, or was put back meanwhile, takes back what was said at once, if nothing was said
    // since; the failure itself is said by the act it failed for.
    const unsay = (): void => {
      if (deps.statusSays(said)) deps.dismissStatus();
    };
    const unsaying = (error: unknown): never => {
      unsay();
      throw error;
    };
    if (marking) await marking.catch(unsaying);
    if (!(await deps.doneSaved(ids))) return unsay();
    if (!stands()) return unsay();
    const mark = await deps.markReadInService(channel, id, threadId, stands);
    if (!stands() || channel !== String(deps.channelId()) || !deps.statusSays(said)) return;
    deps.setStatus(wasDone ? deps.doneReadWords(mark, also) : deps.serviceReadWords(mark, also));
  }

  return {
    readCollapseFromKeyboard(target) {
      const { pane, row, took } = deps.rowForAct(target);
      const ids = row ? deps.idsOf(row) : [];
      if (!pane || !row || ids.length === 0) return took;
      deps.runQuietly(() => readAndCollapse(pane, row, ids));
      return true;
    },
    readAndCollapse,
  };
}
