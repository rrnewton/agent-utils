// Every unconfirmed send, asked of the server once after a load and once more
// after each credential forget (`#468 send-dedupe`; `#624
// voice-page-modularity`, moved from the legacy script into core/outbox;
// `#3469` fold for the second ask). What asking one is, and when it is left
// alone, is the page's.
//
// The two asks aren't the same act. The load's may post a send the ask proves
// never left, as it always could, where no forget marked the entry: nobody
// changed the credential, and the entry is this sign-in's own work left
// behind. The forget's may not. A plain latch reset would have let that
// settle clear `resolveOnly` on a never-left answer and post an old send
// fresh under the replacement, and a limit carried by one settle wasn't
// enough either, since a stream echo asks plainly afterwards. The forget
// marks the entries themselves (`dispatch.ts`); this owner only says an ask
// is owed, and the settle pays it only for entries already carrying the
// mark (`#3469`). Nothing here remembers which entries those were, and it
// doesn't need to: the proof can land long after the reader resumed
// sending under the replacement, and the mark, taken when the credential
// went, is what tells the forget's own work from the new. A
// marked entry read back after a reload is ask-only at the load's settle
// too, because the credential changed whether this page saw it or not.

/** What asking needs: the outbox's ids, and the ask for one of them. */
export interface UnconfirmedSendsDependencies {
  ids(): Iterable<string>;
  /** Ask about `id`; `askOnly` where a forget owes the ask, paid only for a marked entry. */
  settle(id: string, askOnly: boolean): void;
}

/** Once per load, and once per credential that follows a forget. */
export interface UnconfirmedSends {
  /**
   * Ask about every send in the outbox where an ask is owed: the load's, with
   * its own behaviour, or a forget's, which is ask-only. Later calls with
   * nothing owed do nothing.
   */
  settleOnce(): void;
  /** The credential went: the next proved token asks, and only asks. */
  forget(): void;
}

export function createUnconfirmedSends(deps: UnconfirmedSendsDependencies): UnconfirmedSends {
  let settledAtLoad = false;
  let askOnlyOwed = false;
  return {
    settleOnce() {
      // A forget before the first proof makes even that ask ask-only, since
      // the credential the entries were left under is already gone by then.
      if (settledAtLoad && !askOnlyOwed) return;
      const askOnly = askOnlyOwed;
      settledAtLoad = true;
      askOnlyOwed = false;
      for (const id of [...deps.ids()]) deps.settle(id, askOnly);
    },
    forget() {
      askOnlyOwed = true;
    },
  };
}
