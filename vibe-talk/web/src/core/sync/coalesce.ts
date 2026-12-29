// Coalescing a burst of live edits and removals into authoritative re-reads without leaving a stale tail
// (`#624 voice-page-modularity`, moved from the legacy script into core/sync): whether a re-read is owed,
// whether one is running, and the loop that waits out an ordinary read already in flight and reads again
// while more were asked for. The read itself, and whether a hidden page asks at all, are the page's.

import type { ClockPort } from "../../ports/index.ts";

/** What the re-reads ask of the page. */
export interface MutationRefreshDependencies {
  readonly clock: ClockPort;
  /** Whether an ordinary page read is on the wire now. */
  busy(): boolean;
  /** One authoritative re-read: the channel's view, then the thread on the right. */
  read(): Promise<void>;
  /** Run the loop, its failures caught quietly (`refreshQuietly`). */
  launch(run: () => Promise<void>): void;
  captureCredential?(): () => boolean;
}

/** The re-reads' one command. */
export interface MutationRefresh {
  /** An edit or a removal arrived: re-read, once for a whole burst, and again for one arriving during it. */
  request(): void;
  /**
   * The credential went (`#3469` review): a refresh waiting out a busy read must
   * not go out afterwards with the token that was just refused. The generation
   * is what the loop checks, since clearing the owed flag alone can't stop a
   * loop already past it.
   */
  forget(): void;
}

/** Nothing owed, nothing running. */
export function createMutationRefresh(deps: MutationRefreshDependencies): MutationRefresh {
  let liveMutationRefreshRunning = false;
  let liveMutationRefreshNeeded = false;
  let generation = 0;

  function request(): void {
    liveMutationRefreshNeeded = true;
    if (liveMutationRefreshRunning) {
      return;
    }
    liveMutationRefreshRunning = true;
    const stands = deps.captureCredential?.() ?? (() => true);
    const asked = generation;
    deps.launch(async () => {
      try {
        while (liveMutationRefreshNeeded && asked === generation && stands()) {
          liveMutationRefreshNeeded = false;
          // If an ordinary page read is already in flight, wait for it. It may have started before
          // the adapter applied this mutation, so treating it as the refresh could preserve a stale
          // row forever. A generation that ends meanwhile ends the wait too
          // (`#3469` fold), rather than spinning every fifty milliseconds behind
          // a read whose answer nobody will use.
          while (deps.busy() && asked === generation && stands()) {
            await new Promise<void>((resolve) => {
              deps.clock.setTimeout(resolve, 50);
            });
          }
          if (asked !== generation || !stands()) return;
          await deps.read();
        }
      } finally {
        liveMutationRefreshRunning = false;
        // A request that arrived while this loop was running set `needed` and
        // returned, trusting the loop to take it. Where the loop then left on
        // its generation — the credential went, and a mutation under the next
        // one arrived in the window before it noticed — nobody looked at the
        // flag again, and that refresh was owed for good with nothing running
        // to pay it. The loop that clears `running` relaunches it.
        if (liveMutationRefreshNeeded) request();
      }
    });
  }

  return {
    request,
    forget() {
      generation += 1;
      liveMutationRefreshNeeded = false;
    },
  };
}
