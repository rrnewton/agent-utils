// How old what is on screen is, said over the list and on the right column's line
// (`#624 voice-page-modularity`, moved from the legacy script as a pure move, cleared
// by name with the scroll owner). Words and order are as they were in the script, and
// the room is none (`#1320`: the pill floats over the list and reserves no band, so
// `#1210`'s no-shift holds with nothing held statically). The load state, the words
// for stale, and the place-keeping are the page's, handed in.

import type { ClockPort, TimerHandle } from "../../ports/index.ts";

/**
 * How long a current ("Live · updated …") pill stays before it takes itself away, in ms
 * (`#1837 vibe-talk-status-pill-avoids-text`): current is idle information, the head-of-list
 * twin of "Ready.", so it leaves on the status line's clock. Stale, offline and failed
 * wording is a warning and stays while it is true.
 */
const FRESHNESS_FRESH_DISMISS_MS = 7000;

/**
 * How long a noted provider ceiling may claim another surface's failure
 * without a read noting it again, in ms (`#3331 vibe-refresh-one-cause`).
 * The wire carries no expiry for `provider_rate_limited`, and the polls
 * that note it run every 45 seconds (the thread list every minute), so
 * five quiet minutes mean the evidence has stopped, whatever stopped it.
 * Expiry ends the borrowing only: a column whose own copy is still that
 * stale copy goes on saying so in its own words.
 */
const FRESHNESS_RATE_NOTICE_MS = 300000;

/** The load state, as freshness reads it. */
export interface FreshnessLoadState {
  freshness: string;
  freshAt: number;
  refreshing: boolean;
  /** Why the server says the rows' copy is old (`#2582`), or null when it does not say. */
  staleReason?: string | null;
}

/** What saying how fresh the rows are asks of the page. */
export interface FreshnessDependencies {
  readonly clock: ClockPort;
  now(): number;
  loadState(): FreshnessLoadState;
  side(): boolean;
  el(id: string): HTMLElement;
  leftEl(id: string): HTMLElement;
  stamp(at: number): string;
  liveAttached(): boolean;
  liveDelivery(): string;
  staleWords(state: string, at: number, refreshing: boolean, what: string, service: () => string, reason?: string | null): string;
  chatServiceOf(channel: unknown): string;
  selectedChannelId(): unknown;
  view(): string;
  searchOpen(): boolean;
  columnsShown(): boolean;
  sideColumn(): { mode: string };
  mainColumn(): unknown;
  inColumn<T>(column: unknown, act: () => T): T;
  sideColumnUp(): boolean;
  threadListFailure(channel: string): string;
  threadListLandedAt(channel: string): number;
  setTextIfChanged(node: HTMLElement, text: string): void;
  holdingReader(act: () => void): void;
  keepingCardPlace(act: () => void): void;
}

/** Setting and drawing how fresh the rows are. */
export interface Freshness {
  /**
   * Set the rows' freshness. `staleReason` is a landed read's stated reason (`#2582`); a
   * state set without one (a read failure's, say) clears any reason an earlier read left,
   * so its words never borrow evidence they did not arrive with.
   */
  setChannelFreshness(state: string, staleReason?: string | null): void;
  renderChannelFreshness(): void;
  renderSideFreshness(): void;
}

/** Freshness over `deps`. */
export function createFreshness(deps: FreshnessDependencies): Freshness {
  let freshTimer: TimerHandle | null = null;
  let freshArmedFor = "";
  // `#3235`: the exact notice the reader dismissed. A changed notice draws again.
  let dismissed = "";
  // `#3331 vibe-refresh-one-cause`: one provider ceiling, one dated page
  // notice, painted on one surface. The pill owns it whenever the pill is
  // on screen; the thread list on its own hides the pill in the stylesheet
  // (`#281`), so only there does the side line carry it. Everywhere else a
  // surface the ceiling explains stays quiet instead of painting the same
  // cause again. A read notes the ceiling in `setChannelFreshness`, never
  // a render, so a repaint cannot renew evidence nobody read again.
  let rateNotice: { provider: string; at: number; seenAt: number; state: string; text: string } | null = null;
  let rateTimer: TimerHandle | null = null;

  function liveRateNotice(): typeof rateNotice {
    if (!rateNotice) return null;
    if (rateNotice.provider !== deps.chatServiceOf(deps.selectedChannelId())) return null;
    return deps.now() - rateNotice.seenAt < FRESHNESS_RATE_NOTICE_MS ? rateNotice : null;
  }

  function clearRateNotice(): boolean {
    if (rateTimer !== null) deps.clock.clearTimeout(rateTimer);
    rateTimer = null;
    const had = rateNotice !== null;
    rateNotice = null;
    return had;
  }

  function armRateExpiry(delay: number): void {
    if (rateTimer !== null) deps.clock.clearTimeout(rateTimer);
    rateTimer = deps.clock.setTimeout(() => {
      rateTimer = null;
      if (!rateNotice) return;
      const left = FRESHNESS_RATE_NOTICE_MS - (deps.now() - rateNotice.seenAt);
      if (left > 0) { armRateExpiry(left); return; }
      rateNotice = null;
      deps.inColumn(deps.mainColumn(), () => renderChannelFreshness());
      if (deps.sideColumnUp()) renderSideFreshness();
    }, delay);
  }

  /**
   * What a read's freshness does to the page notice: a ceiling notes or
   * renews it (the same provider keeps the oldest copy either column
   * holds; another provider, or one noted after expiry, is a new notice),
   * and anything else ends it. A success therefore clears it, and a newer
   * cause — a timeout, an offline read, saved rows on a new screen —
   * replaces it rather than standing under a ceiling that may be gone.
   * Returns whether the notice changed, which is when the other surface
   * needs repainting too.
   */
  function noteFreshness(state: string, reason: string | null | undefined): boolean {
    const at = deps.loadState().freshAt;
    if (reason !== "provider_rate_limited" || !at) return clearRateNotice();
    const provider = deps.chatServiceOf(deps.selectedChannelId());
    const seenAt = deps.now();
    const renewing = rateNotice !== null && rateNotice.provider === provider &&
      seenAt - rateNotice.seenAt < FRESHNESS_RATE_NOTICE_MS;
    const oldest = renewing && rateNotice ? Math.min(rateNotice.at, at) : at;
    const worst = renewing && rateNotice?.state === "failed" ? "failed" : state;
    rateNotice = {
      provider, at: oldest, seenAt, state: worst,
      text: `${provider} rate-limited since ${deps.stamp(oldest)} · last copy shown`,
    };
    armRateExpiry(FRESHNESS_RATE_NOTICE_MS);
    return true;
  }

  function cancelFreshHide(): void {
    if (freshTimer !== null) deps.clock.clearTimeout(freshTimer);
    freshTimer = null;
    freshArmedFor = "";
  }

  function setChannelFreshness(state: string, staleReason?: string | null): void {
    deps.loadState().freshness = state;
    deps.loadState().staleReason = staleReason ?? null;
    const noticeChanged = noteFreshness(state, staleReason);
    renderChannelFreshness();
    // The notice is the page's, so the column that didn't read still needs
    // its surface repainted: a side ceiling puts the notice on the pill,
    // and a main success un-quiets a thread list the notice had claimed.
    if (!noticeChanged) return;
    if (deps.side()) deps.inColumn(deps.mainColumn(), () => renderChannelFreshness());
    else if (deps.sideColumnUp()) renderSideFreshness();
  }

  /**
   * Over the top of the list rather than in it: a sentence at the head of the history scrolls away
   * with it, and the reader is usually at the bottom, which is exactly where "these are old" has to
   * be visible. Hidden while the pull-to-refresh pill is in the same place — a pull at the top. A
   * pull up from the newest line puts that pill at the foot of the list, and this one stays.
   */
  function renderChannelFreshness(): void {
    // The pill floats over the left column and speaks for it. `#229 desktop-two-column`: the right
    // column's freshness is its own, said on a line of that column (`#231 two-column-polish`).
    if (deps.side()) {
      renderSideFreshness();
      return;
    }
    const pill = deps.el("channel-freshness");
    const gesture = deps.el("pull-refresh");
    const at = deps.stamp(deps.loadState().freshAt);
    const refreshing = deps.loadState().refreshing;
    // CURRENT IS SAID TOO, not left blank: a blank pill reads the same as a page that never managed
    // to refresh, which is what a reader opening the app in the car could not tell apart.
    const current = deps.loadState().freshAt
      ? `${deps.liveAttached() && deps.liveDelivery() !== "off" ? "Live · updated" : "Updated"} ${at}` +
        (refreshing ? " · refreshing…" : "") +
        (deps.loadState().freshness === "fresh" && deps.loadState().staleReason === "replies_unread" ? " · some replies not read yet" : "")
      : "";
    const notice = liveRateNotice();
    const text = notice?.text
      || deps.staleWords(deps.loadState().freshness, deps.loadState().freshAt, refreshing, "messages", () => deps.chatServiceOf(deps.selectedChannelId()), deps.loadState().staleReason) || current;
    if (text !== dismissed) dismissed = "";
    pill.textContent = text;
    pill.setAttribute("data-state", notice ? notice.state : deps.loadState().freshness);
    // It gives way to a pull at the TOP, which draws in the same place (a pull up at the foot leaves
    // "Offline" or "Refresh failed" standing, `#188 pull-refresh-bottom`), and — since `#197
    // floating-search` put the search glass on the same line — to the open search bar, which grows
    // along that line across the top of the list.
    pill.hidden = text === "" || text === dismissed || deps.view() !== "discord" ||
      (!gesture.hidden && gesture.getAttribute("data-edge") !== "end") || deps.searchOpen();
    // `#1837`: a current pill takes itself away like "Ready." does; a warning stays.
    const isCurrent = !pill.hidden && text !== "" && text === current && !refreshing;
    // `#1862 vibe-talk-floaters-off-text`: while what it says is current the pill
    // is waited out like the idle "Ready." — announced, not floated over the
    // first card. A warning draws.
    if (isCurrent) pill.setAttribute("data-idle", "");
    else pill.removeAttribute("data-idle");
    if (!isCurrent) cancelFreshHide();
    else if (freshTimer === null || freshArmedFor !== text) {
      cancelFreshHide();
      freshArmedFor = text;
      freshTimer = deps.clock.setTimeout(() => {
        freshTimer = null;
        freshArmedFor = "";
        pill.hidden = true;
      }, FRESHNESS_FRESH_DISMISS_MS);
    }
    const dismiss = deps.el("channel-freshness-dismiss") as HTMLButtonElement;
    dismiss.hidden = pill.hidden || text === current;
    dismiss.onclick = () => { dismissed = text; pill.hidden = true; dismiss.hidden = true; };
    // No room is reserved or released here, or anywhere (#1320, keeping #1210): the pill floats
    // over the list on a zero-height anchor and takes no layout room, so the scroller never
    // resizes and no row moves as freshness appears, clears, or is reworded. Callers that land
    // a row measure the pill as drawn (`floatingClearance`), which is unchanged.
  }

  /**
   * The right column's line saying how old its rows are: drawn only when it changed, and only when
   * they are not current. `#231 two-column-polish`. A thread says what its own reads have said, as
   * the pill says Main's; the cards say what the thread list's reads have said, by the newest that
   * landed — else by the left column's, whose store the cards are drawn from — and nothing once one
   * lands again.
   */
  function renderSideFreshness(): void {
    const line = deps.leftEl("side-freshness");
    let state = "fresh";
    let text = "";
    if (deps.columnsShown() && deps.sideColumn().mode === "thread") {
      const [sideState, reason, words] = deps.inColumn(deps.sideColumn(), () =>
        [deps.loadState().freshness, deps.loadState().staleReason,
          deps.staleWords(deps.loadState().freshness, deps.loadState().freshAt, deps.loadState().refreshing, "messages", () => deps.chatServiceOf(deps.selectedChannelId()), deps.loadState().staleReason)] as const);
      state = sideState;
      // The pill paints a ceiling this thread shares — the live page
      // notice, or Main's own stale copy once that notice expired — so
      // the thread stays quiet rather than saying the same cause twice.
      // With neither standing, this thread's copy is the only evidence
      // left, and it says so itself.
      const shared = reason === "provider_rate_limited" && (liveRateNotice() !== null ||
        deps.inColumn(deps.mainColumn(), () => deps.loadState().staleReason) === "provider_rate_limited");
      text = shared ? "" : words;
    } else if (deps.sideColumnUp()) {
      const channel = String(deps.selectedChannelId());
      state = deps.threadListFailure(channel) || "fresh";
      const landedAt = deps.threadListLandedAt(channel);
      const at = landedAt || deps.inColumn(deps.mainColumn(), () => deps.loadState().freshAt);
      // The thread list carries no reason of its own, so a ceiling claims
      // its failure only on evidence that ties them: the same provider,
      // noted recently enough (`liveRateNotice`), and no list landing
      // since the ceiling was noted — a landing after it means this
      // failure is newer than the evidence. Offline is never a ceiling.
      const notice = state === "failed" ? liveRateNotice() : null;
      const tied = notice !== null && landedAt <= notice.seenAt ? notice : null;
      // With no time to give, the state alone, rather than a time nothing was read at.
      text = state === "fresh" ? ""
        : tied ? (deps.columnsShown() ? "" : tied.text)
        : at ? deps.staleWords(state, at, false, "threads", () => deps.chatServiceOf(deps.selectedChannelId()))
        : state === "offline" ? "Offline" : "Refresh failed";
    }
    deps.setTextIfChanged(line, text);
    if (line.getAttribute("data-state") !== state) line.setAttribute("data-state", state);
    const hide = text === "";
    if (line.hidden === hide) return;
    // The line's height comes out of the list's below it, which browser scroll anchoring does not
    // hold: a reader of the thread keeps the line they are on, or the newest line (`holdingReader`).
    const toggle = () => {
      line.hidden = hide;
    };
    if (deps.columnsShown() && deps.sideColumn().mode === "thread") deps.inColumn(deps.sideColumn(), () => deps.holdingReader(toggle));
    // `#261 two-column-connectors`: and a reader of the cards keeps theirs, the foot above all.
    else deps.keepingCardPlace(toggle);
  }

  return { setChannelFreshness, renderChannelFreshness, renderSideFreshness };
}

// What the page and the tests use of it.
export { FRESHNESS_FRESH_DISMISS_MS, FRESHNESS_RATE_NOTICE_MS };
