// The page going hidden and coming back (`#203 incremental-refresh`, `#226 page-energy-profile`;
// `#624 voice-page-modularity`, moved from the legacy script into view/shell beside
// documentlisteners.ts): the away clock, what a hidden page owes on return, and the refresh a long
// absence earns. What each act does is the page's, handed in as it was taken here.

/** What the page's visibility answer asks of the page. */
export interface PageVisibilityDependencies {
  /** Keep the call's screen wake lock in step with the page. */
  syncScreenWakeLock(): void;
  /** Whether the page is hidden now. */
  hidden(): boolean;
  /** Note the page went hidden at `at`. */
  hide(at: number): void;
  /** Whether a call's socket is open. */
  callSocketOpen(): boolean;
  /** Note a call was open while the page hid. */
  noteHiddenDuringCall(): void;
  /** Stop reading a channel nobody can see. */
  pauseWhileHidden(): void;
  /** Note the page is back at `at`. */
  noteVisibleAt(at: number): void;
  /** How long the reader was away, the page back at `at`. */
  awayMs(at: number): number;
  /** A send whose wait ran out while the reader was away goes now. */
  resumeOutgoingRetries(): void;
  /**
   * A proof is owed or armed (`#3469` fold, core review): another tab
   * replaced the token while the page was hidden, or a transient failure's
   * retry is waiting. A hidden page doesn't read in a pocket, so either one
   * waits for this return and goes now rather than a further wait after it.
   */
  recoverCredential?(): void;
  /** What the stream delivered while the page was hidden, or null. */
  catchUpHiddenArrivals(): string | null;
  /** Whether reply arrows are owed a measure. */
  replyArrowsOwed(): boolean;
  /** Measure the reply arrows. */
  measureReplyArrows(): void;
  /** Run `act` in the other column. */
  inOtherColumn(act: () => void): void;
  /** The live stream's held resume, taken. */
  takeStreamResume(): unknown;
  /** Whether the channel poll is paused. */
  pollPaused(): boolean;
  /** When the channel poll is due. */
  pollDueAt(): number;
  /** How long away earns a refresh on return. */
  visibleRefreshMs: number;
  /** The view the main screen shows ("voice" or "discord"). */
  view(): string;
  /** Whether the chosen service threads. */
  threading(): boolean;
  /** Whether the server's client config has been applied. */
  configApplied(): boolean;
  /** The channel chosen now. */
  selectedChannelId(): unknown;
  /** Run a quiet refresh of the channel. */
  refreshQuietly(run: () => Promise<void>): () => void;
  /** An edit the stream delivered is read for wherever the reader is. */
  refreshAfterLiveMutation(): void;
  /** When replay began. */
  replayStarted(): unknown;
  /** Read the channel again, keeping the reader's place. */
  loadDiscordVisible(): Promise<boolean>;
  /** Read the side column again. */
  readSideColumn(reason: string, since: unknown): Promise<boolean>;
  captureCredential?(): () => boolean;
  /** Bring the live stream back from what it held. */
  resumeLiveStream(resume: unknown): void;
  /** Resume polling, fresh, now or at rest. */
  resumePolling(mode: string): void;
  /** The clock, as the page reads it. */
  now(): number;
}

/** The page's visibility answer: its one command, heard on `visibilitychange`. */
export interface PageVisibility {
  /** The page went hidden, or came back. */
  onVisibility(): void;
}

/** Made once, where the page wires its document listeners. */
export function createPageVisibility(deps: PageVisibilityDependencies): PageVisibility {
  function onVisibility(): void {
    deps.syncScreenWakeLock();
    if (deps.hidden()) {
      deps.hide(deps.now());
      // Only a call can be suspended. Hiding an idle page is not an event.
      if (deps.callSocketOpen()) {
        deps.noteHiddenDuringCall();
      }
      // `#226 page-energy-profile`. Nor is refreshing a channel nobody can see.
      deps.pauseWhileHidden();
      return;
    }
    const visibleAt = deps.now();
    deps.noteVisibleAt(visibleAt);
    const away = deps.awayMs(visibleAt);
    // Before anything resumes: where a replacement is owed its proof, the
    // forget has already stopped the stream and the poll and taken what
    // arrived while hidden, so the resumes below find nothing of the old
    // credential's to take up, and sign-in reads for itself.
    deps.recoverCredential?.();
    // This return's own capture (`#3469`), behind recovery: resuming
    // the stream, starting the refresh and catching up arrivals can
    // each take a capture and forget nested in this stretch, and
    // nothing behind one of them may read or re-arm the poll the
    // forget stopped. Where a proof is running the config hasn't
    // applied, so the refresh branch below doesn't run anyway.
    const stands = deps.captureCredential?.() ?? (() => true);
    if (!stands()) return;
    // `#195 send-resilience`. A phone holds a hidden page's timers; a send whose wait ran out
    // while the reader was away goes now, not a further wait after they are back.
    deps.resumeOutgoingRetries();
    if (!stands()) return;
    // `#226 page-energy-profile`. What the stream delivered while the page was hidden is drawn
    // now, from the store, and the arrows a hidden page did not measure are measured.
    const owed = deps.catchUpHiddenArrivals();
    if (!stands()) return;
    if (deps.replyArrowsOwed()) deps.measureReplyArrows();
    deps.inOtherColumn(() => {
      if (deps.replyArrowsOwed()) deps.measureReplyArrows();
    });
    const resume = deps.takeStreamResume();
    const pollDue = deps.pollPaused() && deps.pollDueAt() <= visibleAt;
    // `#203 incremental-refresh`. Coming back to the channel after a while is the moment a
    // reader most wants it current, and a phone held the poll's timer the whole time it was
    // away. Only what changed is asked for, so this costs one small read rather than the next
    // poll's wait. `#226`: and after any absence the stream delivered something in, the poll
    // came due in, or that let the stream go.
    if ((away >= deps.visibleRefreshMs || owed !== null || pollDue || resume !== null) &&
        deps.view() === "discord" && deps.threading() && deps.configApplied() && deps.selectedChannelId()) {
      // `#3207`: the stream first, in the same tick — a hung read must not hold
      // it. Replay dedups against the store and the ledger queues at most one
      // extra cache-priced read for a tail mutation the visible read cannot
      // answer for; that is the price, stated.
      deps.resumeLiveStream(resume);
      if (!stands()) return;
      deps.refreshQuietly(async () => {
        if (!stands()) return;
        if (owed === "mutation") deps.refreshAfterLiveMutation();
        else {
          const since = deps.replayStarted();
          if (await deps.loadDiscordVisible()) await deps.readSideColumn("visible", since);
        }
      })();
      // Starting the refresh can forget nested here, since its read
      // captures synchronously; the poll isn't resumed behind it.
      if (stands()) deps.resumePolling("fresh");
      return;
    }
    // An edit the stream delivered is read for wherever the reader is, as it was when it arrived.
    if (owed === "mutation") deps.refreshAfterLiveMutation();
    if (!stands()) return;
    deps.resumeLiveStream(resume);
    if (stands()) deps.resumePolling(pollDue ? "now" : "rest");
  }

  return { onVisibility };
}
