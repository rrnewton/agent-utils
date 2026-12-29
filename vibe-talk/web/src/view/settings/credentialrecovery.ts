// Proving a credential the page hasn't proved yet, and asking again where
// the server simply didn't answer (`#3469` fold, core review).
//
// The forget used to leave recovery to the channel poll: forty-five seconds
// away, and only where the channel was the view on screen. One sign-in on a
// zero timer fixed the ordinary replacement, but a transient failure still
// fell back on that poll, whose timer dies off-channel — so Documents and
// Voice sat emptied until the reader navigated or saved again, and nothing
// anywhere would make a second attempt. This owner keeps the whole question
// instead. A replacement gets its proof at once, a failure that refused
// nothing gets another attempt on this timer whatever view is up, and the
// asking stops as soon as a config applies, the token stands refused, or
// sign-in answers with a refusal of its own.

/**
 * How long a transient failure waits before sign-in asks again. Long enough
 * that a server that's down isn't kept busy by every open page, and well
 * inside the channel poll's forty-five seconds, since an emptied pane is
 * what the reader is looking at meanwhile. No bound on the attempts: the
 * config applying, a refusal, signing out and hiding the page all stop
 * them, and a page left open overnight should still be signed in by morning.
 */
export const CREDENTIAL_RECOVERY_RETRY_MS = 15000;

/** What recovery asks of the page. */
export interface CredentialRecoveryDependencies {
  /** The token held now, or "" for none. */
  token(): string;
  /** Whether the server has already refused that token outright. */
  refused(): boolean;
  /** Whether a client-config answer stands applied. */
  configApplied(): boolean;
  /** Whether the page is out of sight (`document.hidden`). */
  hidden(): boolean;
  /**
   * Prove the token held now. True where a config applied and also where the
   * server didn't answer — sign-in keeps the main screen for that one — so
   * `configApplied` is what tells the two apart. False is a refusal, no
   * token, or a proof a newer credential overtook.
   */
  signIn(): Promise<boolean>;
  setTimeout(run: () => void, ms: number): ReturnType<typeof setTimeout>;
  clearTimeout(timer: ReturnType<typeof setTimeout>): void;
}

/** Recovery, as the forget, sign-in and the visibility answer call it. */
export interface CredentialRecovery {
  /** Another tab's replacement stands unproven: prove it at once. */
  schedule(): void;
  /** Sign-in met a failure that refused nothing: ask again on this timer. */
  retryLater(): void;
  /** The page is back: what a hidden page owed, or had armed, goes now. */
  onReturn(): void;
  /** No token stands to prove: nothing owed or armed survives the sign-out. */
  stop(): void;
}

/** Nothing owed, armed or running. */
export function createCredentialRecovery(deps: CredentialRecoveryDependencies): CredentialRecovery {
  let timer: ReturnType<typeof setTimeout> | null = null;
  /** A hidden page owes a proof it wouldn't read for in a pocket. */
  let owed = false;
  let running = false;
  /** A newer credential arrived while a proof was on the wire. */
  let again = false;

  /**
   * Whether there's a proof worth making now. A refused token stays down
   * until the reader saves one again, none has already put the sign-in
   * screen up, and an applied config needs no second proof beside the poll.
   */
  const wanted = (): boolean => Boolean(deps.token()) && !deps.refused() && !deps.configApplied();

  function disarm(): void {
    if (timer !== null) deps.clearTimeout(timer);
    timer = null;
  }

  function arm(ms: number): void {
    disarm();
    timer = deps.setTimeout(() => {
      timer = null;
      void attempt();
    }, ms);
  }

  async function attempt(): Promise<void> {
    if (running) return;
    // Hidden in the moment between the arming and this timer, or hidden for
    // a whole retry wait on a phone that holds timers: owed either way.
    if (deps.hidden()) {
      if (wanted()) owed = true;
      return;
    }
    owed = false;
    if (!wanted()) return;
    running = true;
    try {
      for (;;) {
        again = false;
        const answered = await deps.signIn();
        // A replacement that arrived on the wire is proved next, at once,
        // rather than behind a retry wait its own clear didn't earn. Hidden
        // meanwhile, it's owed instead and the return pays it.
        if (again && wanted()) {
          if (!deps.hidden()) continue;
          owed = true;
          return;
        }
        if (!wanted()) return;
        // False without a newer credential is a refusal sign-in has already
        // worded, a scoped one included: asking every fifteen seconds would
        // meet the same answer and put the sign-in screen back up each time.
        if (!answered) return;
        if (deps.hidden()) {
          owed = true;
          return;
        }
        arm(CREDENTIAL_RECOVERY_RETRY_MS);
        return;
      }
    } finally {
      running = false;
    }
  }

  return {
    schedule() {
      if (!wanted()) return;
      if (deps.hidden()) {
        owed = true;
        return;
      }
      if (running) {
        again = true;
        return;
      }
      // A zero timer rather than signing in inside the clear, because whoever
      // noticed is often in the middle of its own act — a stream attach, a
      // frame, a read that found the screen another token's — and the clear it
      // triggered shouldn't have a proof starting underneath it. Re-arming
      // also coalesces a storage event and the request behind it into one
      // proof, and it takes a retry wait an older credential had armed away
      // from the replacement, which hasn't failed at anything yet.
      arm(0);
    },
    retryLater() {
      // The attempt that just failed arms its own retry as it ends, where
      // this is that attempt speaking; a boot, a Save or a poll that failed
      // outside one is who needs a timer from here.
      if (running || !wanted()) return;
      if (deps.hidden()) {
        owed = true;
        return;
      }
      if (timer === null) arm(CREDENTIAL_RECOVERY_RETRY_MS);
    },
    onReturn() {
      if (!owed && timer === null) return;
      owed = false;
      disarm();
      if (running) {
        again = true;
        return;
      }
      void attempt();
    },
    stop() {
      owed = false;
      again = false;
      disarm();
    },
  };
}
