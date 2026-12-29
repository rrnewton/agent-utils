// Sign-in: the token proved, saved and forgotten (`#63 status-line-placement`, `#616
// composer-no-autofill`, `#625 signin-flash`, `#18 offline-message-cache`, `#189 restore-ui-state`,
// `#457 settings-server-side`, `#462 webapp-deep-links`, `#543 in-app-message-links`, `#468
// send-dedupe`; `#624 voice-page-modularity`, moved from the legacy script into view/settings for
// the plan's step 17): what the sign-in screen says with nothing stored, the proof of the saved
// token against client-config, Save reading the token back, and Forget closing the stream before
// the credential goes. Every owner it touches is handed in; the words are the page's as they were.

import type { ClientConfigLike } from "./clientconfig.ts";

/** The Save button's resting words. */
export const SAVE_LABEL = "Save token";

export interface SignInDependencies {
  el(id: string): HTMLElement;
  field(id: string): { value: string };
  token(): string;
  signedOutByRename(): boolean;
  config(): Promise<ClientConfigLike>;
  /** Answers whether the config finished: false where its credential went inside it (`#3469`). */
  applyClientConfig(config: ClientConfigLike, stands?: () => boolean): boolean;
  /** The page's one credential forget, every surface (`#3469` review). */
  forgetMessages(): void;
  /**
   * The reader changed storage here to `expected`, so the session adopts that
   * rather than noticing it as another tab's, and no refusal stands (`#3469`
   * fold). Naming it matters: another tab can write between a readback and
   * this call, and adopting whatever stood then took its token on without
   * the clear its replacement was owed.
   */
  adoptCredential?(expected: string): void;
  /**
   * Claim the channel screen for the token held now (`#3469` fold). The forget
   * a save runs first claims it for the token going away, since that's what's
   * in storage then, so the first read behind a proved replacement found the
   * mismatch and ran the whole clear again.
   */
  claimScreen?(): void;
  /**
   * Capture the credential this act belongs to, as a closure answering whether
   * it still stands (`#3469` fold). Plain, because this view may not name the
   * package that owns the session.
   */
  captureCredential?(): () => boolean;
  /**
   * A proved token reads for the panes still standing where the reader left
   * them (`#3469` fold): Documents shown again, a standing Transcripts index
   * reopened. Lists, not the open document or the day's place.
   */
  recoverStandingPanes?(): void;
  /**
   * Client-config didn't answer and refused nothing (`#3469` core review):
   * recovery asks again on its own timer. The channel poll can't own this,
   * since its timer dies wherever the channel isn't the view on screen.
   */
  retrySignInLater?(): void;
  showError(text: string): void;
  setStatus(text: string): void;
  refusalSentence(error: { message: string; status?: unknown }): string;
  showScreen(name: string): void;
  loadFreshAt(): unknown;
  setChannelFreshness(state: string): void;
  payReopenRead(): boolean;
  /** `#3207`: arm the poll where no reopen read went out to arm it. */
  schedulePoll(): void;
  channelContextKey(): string;
  threading(): boolean;
  reconcileChannelSnapshot(drawn: { key: string; threading: boolean }): void;
  clearError(): void;
  reopenSavedView(): void;
  setState(state: string): void;
  voiceTranscript(): { loadStoredConversation(): void };
  startSettingsSync(): void;
  /**
   * The token is proven, so words typed while recovery was proving it go
   * now (`#3469`). Their idle timer already fired against a transport
   * that wasn't available yet and deleted itself on the way, so without
   * this they waited for an online or visibility flush.
   */
  flushDraftSync?(): void;
  settleUnconfirmedSends(): void;
  credentialStore(): { keep(value: string): void; forget(): void };
  stopOutgoingSends(): void;
  markSave(label: string, state: string, busy: boolean): void;
  revertSaveLater(run: () => void, ms: number): void;
  settingsSync(): { forget(): void };
  deepLinks: { signOut(): void; noteWritten(address: string): void };
  clearLinkedMark(): void;
  forgetLinkJumps(): void;
  backHistory(): { state: unknown; replaceState(state: unknown, title: string, url: string): void } | null;
  location(): { pathname?: string } | null;
  stopChannelStream(): void;
}

/** Sign-in, as the page calls it. */
export interface SignIn {
  signIn(): Promise<boolean>;
  saveToken(): Promise<void>;
  forgetToken(): void;
  setTokenState(text: string): void;
  noTokenSentence(): string;
}

/** Make sign-in from the page's owners, handed in as they stand. */
export function createSignIn(deps: SignInDependencies): SignIn {
  function setTokenState(text: string): void {
    deps.el("token-state").textContent = text;
  }

  // What the sign-in screen says when there is nothing stored. It carries the INSTRUCTION, not just
  // the fact, because this is now the only place a first-time visitor is told what to do — the
  // load-time status toast that used to say it was a message over a screen that was already
  // asking. `#63 status-line-placement`.
  const NO_TOKEN_YET = "no token saved in this browser — paste your write-scope token above.";

  // The same fact, for the one browser that can explain WHY it is being asked. `#63
  // status-line-placement` put the instruction here rather than in a toast; this keeps it one
  // sentence and adds the cause, because "you were signed out" and "this deployment is broken" look
  // identical from the sign-in screen and only one of them is worth a message to the owner.
  const NO_TOKEN_AFTER_RENAME =
    "this deployment was renamed, so the token saved under its old name is no longer read — " +
    "paste your write-scope token above once and it will stick.";

  /** Whichever of the two sentences this browser has earned. */
  const noTokenSentence = (): string => (deps.signedOutByRename() ? NO_TOKEN_AFTER_RENAME : NO_TOKEN_YET);

  /**
   * The proof on the wire, and whether a newer credential is owed one behind
   * it (`#3469` core review).
   *
   * Nothing guarded this, so a poll, a recovery timer and a Save could each
   * read client-config and apply it in whatever order the answers landed.
   * Joining the standing proof is right only while its credential stands,
   * though: a Save that replaced the token mid-proof would otherwise be
   * handed the old answer's false and nobody would prove the replacement.
   * A caller that finds the flight stood down marks it to run again instead,
   * and every caller gets the newest proof's answer.
   */
  let inFlight: { stands: (() => boolean) | undefined; promise: Promise<boolean> } | null = null;
  let again = false;

  function signIn(): Promise<boolean> {
    if (inFlight) {
      if (inFlight.stands && !inFlight.stands()) again = true;
      return inFlight.promise;
    }
    const flight: { stands: (() => boolean) | undefined; promise: Promise<boolean> } =
      { stands: undefined, promise: Promise.resolve(false) };
    inFlight = flight;
    flight.promise = (async () => {
      try {
        let answered = false;
        do {
          again = false;
          // Whose proof this is, taken before client-config goes out (`#3469`
          // fold). The client's own last check and this landing aren't one
          // step, so a forget already queued between them could clear the
          // page and then have a config read under the old credential applied
          // over it — stream started, scope and channels taken as the new
          // token's. The guard above reads the same capture, which is why
          // it's taken here rather than inside the proof.
          flight.stands = deps.token() ? deps.captureCredential?.() : undefined;
          answered = await signInOnce(flight.stands);
        } while (again);
        return answered;
      } finally {
        inFlight = null;
        again = false;
      }
    })();
    return flight.promise;
  }

  async function signInOnce(stands: (() => boolean) | undefined): Promise<boolean> {
    if (!deps.token()) {
      deps.showScreen("signin");
      return false;
    }
    // A capture that stands down at once (a refused token, a replacement just
    // noticed) proves nothing: the forget's recovery, or the reader's next
    // Save, owns the next proof.
    if (stands && !stands()) return false;
    let config: ClientConfigLike | null = null;
    try {
      config = await deps.config();
    } catch (error) {
      const failure = error as { refused?: boolean; refusal?: string; credentialStale?: boolean; status?: number; message: string; network?: boolean };
      // A newer credential owns the page now; this proof describes neither it nor
      // the server, so it neither signs anyone out nor arms a poll behind it.
      if (failure.credentialStale) return false;
      // The same check the success path makes (`#3469` core review), because a
      // forget queued between the client's last check and this catch is just
      // as able to have a transient failure show the main screen, arm a poll
      // and word a status for a credential nobody holds. An invalid refusal
      // is the one exception: refusing it is what moved the generation, so
      // its capture never stands here, and the reader is still owed the words
      // saying why the page emptied. A scoped refusal ended nothing, so it
      // takes the ordinary check.
      if (stands && !stands() && failure.refusal !== "invalid") return false;
      if (failure.refused) {
        // An invalid token's reads are already gone — the central forget ran before
        // this error reached sign-in (`#3469` review) — and a scoped 403 here kept
        // them, because the token may still read what it read. Only the words and
        // the screen are sign-in's.
        deps.showError(
          failure.status === 403
            ? `That token may read but not post, and this page needs the write-scope one — ` +
                `VIBE_TALK_WRITE_TOKEN rather than VIBE_TALK_READ_TOKEN. The server said: ` +
                `${failure.message}`
            : `This server refused that token: ${failure.message}`
        );
        deps.setStatus(deps.refusalSentence(failure));
        deps.showScreen("signin");
        return false;
      }
      deps.showError(`Signed in, but vibe-talk did not answer: ${failure.message}`);
      deps.showScreen("main");
      // Saved rows stay up, and say they are saved rather than current.
      if (deps.loadFreshAt()) deps.setChannelFreshness(failure.network ? "offline" : "failed");
      // The token was not refused, and no stream will attach until `/client-config` answers: the
      // reopen's read goes now. `#189 restore-ui-state`. Recovery owns asking
      // again (`#3469` core review), on its own timer and whatever view is up,
      // because the poll below dies the moment the channel isn't on screen and
      // a transient failure in Documents or Voice was the last attempt anyone
      // made. `#3207`: with no saved shell nothing was owed and no read armed
      // that poll, so arm it here all the same, for the channel's own sake.
      if (stands && !stands()) return false;
      deps.retrySignInLater?.();
      const paid = deps.payReopenRead();
      // The reopen read's own capture can be what notices a replacement
      // (`#3469`), and arming the poll behind that clear would undo the
      // stop the forget just made.
      if (stands && !stands()) return false;
      if (!paid) deps.schedulePoll();
      return true;
    }
    if (stands && !stands()) return false;
    const drawn = { key: deps.channelContextKey(), threading: deps.threading() };
    // The capture travels into the apply (`#3469`), because checking
    // only in front of it left the whole synchronous stretch unjudged:
    // a capture inside noticed another tab's replacement and ran the
    // forget, and the apply then marked this config applied for it.
    // Recovery owns the proof where this answers false — and where
    // this was recovery's own attempt, `again` already stands.
    if (!deps.applyClientConfig(config as ClientConfigLike, stands)) return false;
    if (stands && !stands()) return false;
    deps.reconcileChannelSnapshot(drawn);
    // The apply isn't the end of the synchronous stretch (`#3469`). The
    // reconcile's draft offer captures, and a swap it noticed ran the
    // whole forget nested here, so every act below that reads, proves
    // or asks is checked in front of it: carrying on would read the
    // entered channel under an unproved replacement on a screen the
    // clear had just claimed for it, set the settings sync proven over
    // the forget's false, spend the standing panes' flag on reads for
    // that token, and answer true to a poll that would then re-arm
    // itself. Nothing marks the config applied again, so recovery
    // still proves the replacement; this is about not leaking its
    // reads first. Each act can also be the one that notices, which is
    // why the checks sit between them rather than once in front.
    if (stands && !stands()) return false;
    deps.clearError();
    deps.showScreen("main");
    // With no saved shell there was no channel to reopen on until now; with one, the channel went up
    // at load and has waited for this to be read. `#189 restore-ui-state`.
    deps.reopenSavedView();
    if (stands && !stands()) return false;
    deps.payReopenRead();
    if (stands && !stands()) return false;
    // Short, because the invitation itself now lives in the empty transcript — the largest thing on
    // an idle screen — rather than competing for the one strip where a phone shows text worst.
    deps.setStatus("Ready.");
    deps.setState("idle");
    // After the screen is up, never before: restoring is a convenience, and a store that is slow or
    // absent must not hold the interface hostage. Not awaited for the same reason.
    deps.voiceTranscript().loadStoredConversation();
    if (stands && !stands()) return false;
    // `#457 settings-server-side`. The token is proven, so the settings sync may read with it:
    // it could not start at load, where a saved token is only a claim `/client-config` tests.
    deps.startSettingsSync();
    if (stands && !stands()) return false;
    // Draft words typed while this proof was on its way (`#3469`): the
    // flush judges each entry against the credential it was typed
    // under, so only this token's words can go.
    deps.flushDraftSync?.();
    if (stands && !stands()) return false;
    // The panes the forget emptied where they stood. Sign-in shows the main
    // screen and reads the channel, but Documents restarts only on a showing
    // and Transcripts kept its flag with no rows, so both sat empty until the
    // reader left and came back.
    deps.recoverStandingPanes?.();
    if (stands && !stands()) return false;
    // `#468 send-dedupe`. What this page left unconfirmed, asked of the server once per load.
    deps.settleUnconfirmedSends();
    return !stands || stands();
  }

  async function saveToken(): Promise<void> {
    deps.clearError();
    // The box is empty once a token has signed in (`#616 composer-no-autofill`), so an empty box with a
    // token saved is a retry of that token, as Save on the box it used to be shown in was.
    const value = deps.field("api-token").value.trim() || deps.token();
    deps.markSave("Saving…", "", true);
    if (!value) {
      deps.markSave(SAVE_LABEL, "", false);
      setTokenState(NO_TOKEN_YET);
      deps.showError("There is nothing to save — paste your write-scope API token first.");
      deps.setStatus("nothing to save");
      return;
    }
    if (value !== deps.token()) {
      deps.stopOutgoingSends();
      // Another credential may not be able to read what this one did.
      deps.forgetMessages();
    }
    try {
      deps.credentialStore().keep(value);
    } catch (_error) {
      // Judged by the readback below, like a keep that silently does
      // nothing (`#3469`): a throw beside a token storage still holds
      // is a save that stands, and one that left the old token there
      // isn't an exception for the guard to word over an emptied page.
    }
    // Read it back rather than assuming: private browsing and a full quota both make setItem throw
    // or silently do nothing, and "saved" would then be a lie the owner only discovers later.
    let held = "";
    try {
      held = deps.token();
    } catch (_error) {
      // Storage that won't even read holds no token this page can prove.
    }
    if (held !== value) {
      deps.markSave(SAVE_LABEL, "", false);
      setTokenState(held ? "the earlier token is still saved in this browser" : NO_TOKEN_YET);
      deps.showError(
        "This browser refused to store the token. Private browsing and a full storage quota both " +
          "do this; the token was NOT saved."
      );
      deps.setStatus("token not saved");
      // The sign-in screen, honestly (`#3469`): the forget above already
      // emptied the page and stopped its poll, so returning where this
      // stood left the old token in storage over nothing, with no adopt
      // and no recovery owed. Proving that token again on the reader's
      // behalf would clear this error on its way to the main screen,
      // which is the one thing they need to see; the box still holds
      // what they pasted, and clearing it and saving retries the old one.
      deps.showScreen("signin");
      return;
    }
    // Adopted and claimed together, once the readback proved storage holds it.
    // Storing the token before the forget would have let every owner reading
    // it during the clear see a credential nobody had proved; claiming here
    // says exactly what's meant, that the empty screen is this token's. The
    // value is named, since another tab can still write between the readback
    // and here, and that token is a replacement rather than this Save's.
    deps.adoptCredential?.(value);
    deps.claimScreen?.();
    deps.markSave("Saved ✓", "ok", false);
    setTokenState("token saved in this browser");
    deps.setStatus("ready");
    deps.revertSaveLater(() => {
      deps.markSave(SAVE_LABEL, "", false);
    }, 2500);
    // Only once the server took it: a refused token stays in the box, to be corrected, not pasted again.
    if (await signIn()) deps.field("api-token").value = "";
  }

  function forgetToken(): void {
    // `#457 settings-server-side`. The next credential is unproven until `signIn` proves it,
    // and the archive was agreed under this one: both go, and the settings read fresh.
    deps.settingsSync().forget();
    deps.clearError();
    // `#462 webapp-deep-links`: signing out forgets where the reader was, address included — a
    // reload after it must not reopen the signed-out reader's place from the query alone.
    deps.deepLinks.signOut();
    deps.clearLinkedMark();
    // `#543 in-app-message-links`: and the jumps taken by links, whose spots are the signed-out reader's.
    deps.forgetLinkJumps();
    try {
      const history = deps.backHistory();
      const loc = deps.location();
      if (history && typeof window === "object" && loc) {
        history.replaceState(history.state, "", loc.pathname || "/");
        deps.deepLinks.noteWritten(loc.pathname || "/");
      }
    } catch (_error) {
      // The address keeps its query; the token is still forgotten.
    }
    // Before the token goes, not after: the stream holds a bearer credential open, and a signed-out
    // page that is still receiving one channel's messages is the leak this control exists to close.
    deps.stopChannelStream();
    deps.stopOutgoingSends();
    deps.forgetMessages();
    deps.credentialStore().forget();
    // The same pair, for no token: without the adoption the first stray timer
    // after a sign-out would spot a replacement and clear the page again, and
    // the screen would still be claimed for the token just removed. No token
    // is named for the same reason: one another tab stored meanwhile gets
    // noticed and recovered, not adopted behind this sign-out.
    deps.adoptCredential?.("");
    deps.claimScreen?.();
    deps.field("api-token").value = "";
    deps.markSave(SAVE_LABEL, "", false);
    setTokenState(NO_TOKEN_YET);
    deps.setStatus("token forgotten");
    deps.showScreen("signin");
  }

  return { signIn, saveToken, forgetToken, setTokenState, noTokenSentence };
}
