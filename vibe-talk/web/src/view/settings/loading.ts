// Settings' Message loading choice (`#2862 vibe-talk-windowed-lists-setting`): Lazy, Balanced or Eager,
// kept on this device. What each choice means is core/settings/loading.ts's; the list reads it on every
// check (the residency budget, the step back, a seam's fill), so a new choice applies without a reload.

import { DEVICE_SETTINGS, messageLoadingOf } from "../../core/settings/index.ts";
import type { DeviceSettings, MessageLoading } from "../../core/settings/index.ts";
import { messageLoadingWords } from "../../present/settings/index.ts";

/** What the choice asks of the page. */
export interface MessageLoadingDependencies {
  /** The element with this id (`el`). */
  lookup(id: string): HTMLElement;
  /** The device's settings (`deviceSettings`). */
  deviceSettings(): DeviceSettings;
}

/** The choice: as kept, drawn, and changed from Settings' select. */
export interface MessageLoadingControl {
  /** The kept choice; Balanced where nothing is kept or storage refuses. */
  stored(): MessageLoading;
  /** Draw the kept choice into the select. */
  render(): void;
  /** Settings' select changed: kept, read back, drawn, and said. */
  changed(): void;
}

export function mountMessageLoading(deps: MessageLoadingDependencies): MessageLoadingControl {
  const stored = (): MessageLoading => deps.deviceSettings().get(DEVICE_SETTINGS.messageLoading);
  function render(): void {
    (deps.lookup("message-loading") as HTMLSelectElement).value = stored();
  }
  return {
    stored,
    render,
    changed() {
      const chosen = messageLoadingOf((deps.lookup("message-loading") as HTMLSelectElement).value);
      let saved = false;
      try {
        deps.deviceSettings().keep(DEVICE_SETTINGS.messageLoading, chosen);
        // Read back rather than assume: private browsing accepts a write and keeps nothing.
        saved = deps.deviceSettings().keptAs(DEVICE_SETTINGS.messageLoading, chosen);
      } catch (_error) {
        saved = false;
      }
      render();
      deps.lookup("message-loading-state").textContent = messageLoadingWords(saved, saved ? chosen : stored());
    },
  };
}
