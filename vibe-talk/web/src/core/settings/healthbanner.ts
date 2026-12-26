// The summaries health banner's failure identity and dismiss decision (`#2720
// vibe-talk-summaries-banner-dismiss`; the banner itself is `#1564`).
//
// One failure, one dismissal. The server's warning headline
// (`summarize/health.rs`, folded by `merge_thread_naming`) names its cause in
// words that move while the failure stands still: thread-naming counts climb,
// the last error's sentence changes. So "the same failure" is the headline's
// class and kind — `rate-limit`, `thread-names-starved`, `fallback:<kind>`,
// `degraded:<kind>` — and only a headline this page cannot classify falls back
// to its exact text. A new failure is a different class, or the same class for
// a different kind: that is what re-opens a dismissed banner.
//
// A dismissal is an owner choice, kept with the other owner prefs under one
// synced key (see `SYNCED_KEYS` in `src/client_settings.rs`): the value is the
// dismissed failure's identity, and no value held is no dismissal. It clears
// when a full client-config refresh carries no warning of that class — a
// recovery the page actually saw — so the same failure recurring afterwards
// shows once again; a failure that flaps away and back between two refreshes
// is never seen gone and stays dismissed.

/** The synced key holding the dismissed failure's identity, or nothing. */
export const SUMMARIZER_BANNER_DISMISSED_KEY = "vibe-talk.voice.summarizer-banner-dismissed";

/**
 * What identifies one summariser failure across its headline's moving words:
 * the failure's class, and for the model classes the kind it serves
 * (`message`, `thread_name`, ...). An unrecognised headline is its own
 * identity, whole, so two different new wordings still read as two failures.
 */
export function summarizerWarningIdentity(warning: string): string {
  const text = warning.trim();
  if (text.startsWith("Summaries are off:")) return "summaries-off";
  if (text.startsWith("Summaries paused:")) return "summaries-exhausted";
  // `#3471`: the server no longer blames a chat service for a summariser rate
  // limit; an older server's named wording still classifies as the same failure.
  if (/^thread names delayed: (?:\S+ )?rate limit\b/.test(text)) return "rate-limit";
  if (text.startsWith("thread names delayed:")) return "thread-names-starved";
  const fallback = /^using \S+ for (\S+):/.exec(text);
  if (fallback && fallback[1]) return `fallback:${fallback[1]}`;
  const degraded = /^summaries degraded for (\S+):/.exec(text);
  if (degraded && degraded[1]) return `degraded:${degraded[1]}`;
  return `other:${text}`;
}

/** What one client-config refresh does to the banner, the marker and the dismissal. */
export interface HealthBannerDecision {
  /** The banner stands, with its ×. */
  readonly showBanner: boolean;
  /** The small marker stands in the banner's slot, one tap from the warning. */
  readonly showMarker: boolean;
  /** The stored dismissal is stale — a different failure, or none — and is cleared. */
  readonly clearDismissal: boolean;
}

/**
 * Decide for one applied warning ("" for a healthy answer) against the stored
 * dismissal's identity (null for none held). Pure: the view owner applies the
 * decision and keeps the words.
 */
export function healthBannerDecision(warning: string, dismissed: string | null): HealthBannerDecision {
  const text = warning.trim();
  if (!text) return { showBanner: false, showMarker: false, clearDismissal: dismissed !== null };
  if (dismissed === summarizerWarningIdentity(text)) {
    return { showBanner: false, showMarker: true, clearDismissal: false };
  }
  return { showBanner: true, showMarker: false, clearDismissal: dismissed !== null };
}
