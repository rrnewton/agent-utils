// How eagerly the page loads messages (`#2862 vibe-talk-windowed-lists-setting`): Settings' "Message
// loading" choice, Lazy, Balanced or Eager, kept on this device.
//
// ONE STRATEGY (`#2426 vibe-talk-sparse-loading-program`; owner 2026-11-27: "we're looking for the new
// smart/incremental loading to become DEFAULT not maintaining multiple strategies"). A choice is a set
// of numbers for the one incremental strategy, never a second code path: how many rows a channel view
// keeps (its newest window, and a far-back island), how close to the top of the list the next older
// page is read, and how far beyond the screen a gap between islands starts filling. Balanced is
// exactly what the page did before the choice existed. Page size stays one page of 50 for every
// choice.
//
// The owner, 2026-11-20: "Need a better name for this feature than "Windowed Lists"... maybe we can
// have a setting for how eager/lazy loading is."

/** The choices, lazy to eager. */
export type MessageLoading = "lazy" | "balanced" | "eager";

/** Every choice, in the order Settings offers them. */
export const MESSAGE_LOADINGS: readonly MessageLoading[] = Object.freeze(["lazy", "balanced", "eager"] as const);

/** What a device that never chose loads: what the page did before the choice existed. */
export const DEFAULT_MESSAGE_LOADING: MessageLoading = "balanced";

/** The numbers one choice gives on one form factor. */
export interface LoadingProfile {
  /** Rows of a channel view's newest window that stay resident (`#2427`, core/channels/residency.ts). */
  readonly newestRows: number;
  /** Rows of one far-back island (`#2426` R2, core/channels/islands.ts). */
  readonly islandRows: number;
  /** How close to the top of the list, in px, the next older page is read (the step back). */
  readonly olderTriggerPx: number;
  /** How far beyond the screen, in px, a gap between islands starts filling and is counted. */
  readonly gapFillMarginPx: number;
}

/** One choice's profile on a phone and on a desk. */
interface LoadingRow {
  readonly phone: LoadingProfile;
  readonly desk: LoadingProfile;
}

const profile = (newestRows: number, olderTriggerPx: number, gapFillMarginPx: number): LoadingProfile =>
  Object.freeze({ newestRows, islandRows: newestRows, olderTriggerPx, gapFillMarginPx });

/**
 * Every choice's numbers. Balanced is the page's numbers from before the choice: 150 rows on a phone
 * and 200 on a desk (`RESIDENT_ROWS_*`, `ISLAND_*`), the step back at 80 px (`OLDER_TRIGGER_PX`) and
 * seams filling 600 px out (`GAP_FILL_MARGIN_PX`); tests/js/core/residency.test.mjs holds them equal.
 * Eager reads ahead by the old render window's prefetch (1,200 px on a phone, 1,600 on a desk) and keeps
 * 300 or 500 rows, well under the 5,000 the owner called too large on 11-27. Lazy keeps 100 rows on
 * either and fills a seam only when it is nearly on screen. Not fewer: at 75 on a phone the islands
 * of `#2426` thrash on a long walk back (a step back, a break-off, the seam filling the middle again,
 * found by tests/residency_browser.py), and 100 is the smallest budget that walk proves.
 */
export const LOADING_PROFILES: Readonly<Record<MessageLoading, LoadingRow>> = Object.freeze({
  lazy: Object.freeze({ phone: profile(100, 80, 200), desk: profile(100, 80, 200) }),
  balanced: Object.freeze({ phone: profile(150, 80, 600), desk: profile(200, 80, 600) }),
  eager: Object.freeze({ phone: profile(300, 1200, 1200), desk: profile(500, 1600, 1600) }),
});

/** The choice `raw` names: a kept value, or anything else, which is Balanced. */
export function messageLoadingOf(raw: unknown): MessageLoading {
  return raw === "lazy" || raw === "eager" || raw === "balanced" ? raw : DEFAULT_MESSAGE_LOADING;
}

/** The numbers `choice` gives on a phone (`phone`) or a desk. */
export function loadingProfile(choice: MessageLoading, phone: boolean): LoadingProfile {
  const row = LOADING_PROFILES[messageLoadingOf(choice)];
  return phone ? row.phone : row.desk;
}
