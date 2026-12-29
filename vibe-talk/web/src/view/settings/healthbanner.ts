// The summaries health banner: what the server's client-config warnings put on the main
// screen, its ×, and the marker that stands in while a failure is dismissed (`#1564`;
// dismissal `#2720 vibe-talk-summaries-banner-dismiss`; the posting line `#2723`).
//
// The banner is the page's one health surface, composed as short chips with their
// full sentences behind its Details disclosure: a summaries failure (the server's
// headline, named "Summaries blocked" for a decided block) and posting as someone
// other than the owner. The × dismisses the summaries failure standing there — its
// class and kind, never its moving words (web/src/core/settings/healthbanner) —
// under the one synced key, so every device of the owner's keeps it down; the
// posting line is not dismissible. In the summaries line's place the marker stands
// in the banner's own slot at the head of the main screen: in flow, never floating,
// so it covers no text; its one tap clears the dismissal and brings the banner
// back. A refresh that carries a different failure, or none, clears the dismissal
// where it stands (the decision's `clearDismissal`), so a failure that recovers
// and later recurs shows once again, while one that flaps inside a single outage —
// never seen gone by any refresh — stays down.
//
// What is kept is handed in as it stands: the dismissal is the device replica's value
// under its synced key, read and written the way every synced setting is (the reconciler
// in web/src/core/settings/sync carries it from there); a change that arrives from
// another device lands through `refresh`, against the last warning this page applied.

import { healthBannerDecision, summarizerWarningIdentity } from "../../core/settings/index.ts";

/** The posting line standing beside a summaries failure, when there is one. */
export interface HealthBannerPosting {
  /** The short line ("Posting as fixture-bot, not you"). */
  readonly short: string;
  /** Its full sentence, behind the Details disclosure. */
  readonly detail: string;
}

/** What the banner asks of the page. */
export interface HealthBannerDependencies {
  el(id: string): HTMLElement;
  /** Run a change that shows, hides, or resizes the banner with the reader held. */
  holdingReader(change: () => void): void;
  /** The dismissed failure's identity as the replica holds it, or null for none. */
  dismissed(): string | null;
  /** Keep one failure's dismissal under its synced key. */
  storeDismissal(identity: string): void;
  /** Forget the kept dismissal: none dismissed. */
  clearDismissal(): void;
}

/** The summaries health banner, as client-config and the settings sync call it. */
export interface HealthBanner {
  /** Put one client-config answer's warnings into force ("" for a healthy summarizer). */
  render(warning: string, posting?: HealthBannerPosting | null): void;
  /** Re-decide against the last warnings applied: a dismissal changed on another device. */
  refresh(): void;
}

/** Make the banner's owner from the page's element hand and kept dismissal. */
export function createHealthBanner(deps: HealthBannerDependencies): HealthBanner {
  /** The warnings this page last applied; "" and null while the server is healthy. */
  let lastWarning = "";
  let lastPosting: HealthBannerPosting | null = null;
  let renderedSignature = "";

  function render(warning: string, posting: HealthBannerPosting | null = lastPosting): void {
    lastWarning = warning.trim();
    lastPosting = posting;
    const decision = healthBannerDecision(lastWarning, deps.dismissed());
    if (decision.clearDismissal) deps.clearDismissal();
    const shortLines: string[] = [];
    const fullLines: string[] = [];
    if (decision.showBanner && lastWarning) {
      // A decided block is named as one; a degraded-but-serving standing
      // keeps the incomplete wording.
      shortLines.push(
        lastWarning.startsWith("summaries blocked:")
          ? "Summaries blocked"
          : lastWarning.startsWith("Summaries are off:")
            ? "Summaries are off: no model configured"
            : lastWarning.startsWith("Summaries paused:")
              ? "Summaries paused: all backends out of tokens"
              : lastWarning.startsWith("Using ")
                ? lastWarning
                : "Summaries may be incomplete",
      );
      fullLines.push(lastWarning);
    }
    if (lastPosting) {
      shortLines.push(lastPosting.short);
      fullLines.push(lastPosting.detail);
    }
    const markerShown = decision.showMarker && shortLines.length === 0;
    const dismissShown = decision.showBanner && lastWarning !== "";
    const signature = `${shortLines.join("\n")}\n\0\n${fullLines.join("\n")}\n\0\n${markerShown}\n${dismissShown}`;
    if (signature === renderedSignature) return;
    renderedSignature = signature;
    const banner = deps.el("summarizer-health-banner");
    const draw = (): void => {
      const showing = shortLines.length > 0;
      // Hide before clearing: the banner leaves at the height it stands at,
      // rather than shrinking in place first and leaving second.
      if (!showing) banner.hidden = true;
      const detail = deps.el("summarizer-health-detail");
      const doc = detail.ownerDocument;
      if (doc && typeof detail.replaceChildren === "function") {
        detail.replaceChildren(
          ...shortLines.map((line) => {
            const chip = doc.createElement("span");
            chip.className = "health-line";
            chip.textContent = line;
            chip.title = line;
            return chip;
          }),
        );
      } else {
        detail.textContent = shortLines.join("\n");
      }
      deps.el("summarizer-health-full-text").textContent = fullLines.join("\n");
      deps.el("summarizer-health-full").hidden = fullLines.length === 0;
      deps.el("summarizer-health-dismiss").hidden = !dismissShown;
      deps.el("summarizer-health-marker").hidden = !markerShown;
      if (showing) banner.hidden = false;
    };
    // A render that leaves a hidden banner hidden moves nothing on screen and
    // holds nothing, since holding would snap a reader inside the bottom slack
    // onto the newest line; every other render runs with the reader held.
    if (banner.hidden && shortLines.length === 0) draw();
    else deps.holdingReader(draw);
  }

  deps.el("summarizer-health-dismiss").addEventListener("click", () => {
    if (lastWarning) deps.storeDismissal(summarizerWarningIdentity(lastWarning));
    render(lastWarning);
  });
  deps.el("summarizer-health-marker").addEventListener("click", () => {
    deps.clearDismissal();
    render(lastWarning);
  });

  return { render, refresh: () => render(lastWarning) };
}
