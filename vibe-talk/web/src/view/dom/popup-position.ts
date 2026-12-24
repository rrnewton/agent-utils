// Popup placement (`#1544 documents-desktop-control-bar`): a popup centres
// over the button that opened it and is clamped inside the viewport, so a
// button near an edge never pushes its popup off-screen. Pure arithmetic
// first, so the clamp can be unit-checked without a DOM.

/** Left edge (viewport coordinates) centring a popup over its button, clamped. */
export function centredPopupLeft(
  buttonCentre: number,
  popupWidth: number,
  viewportWidth: number,
  margin = 8,
): number {
  const ideal = buttonCentre - popupWidth / 2;
  const max = Math.max(margin, viewportWidth - margin - popupWidth);
  return Math.min(Math.max(ideal, margin), max);
}

/**
 * Centre `popup` over `button` horizontally, clamped to the viewport.
 * Vertical placement stays the stylesheet's (above the bar, or below it in
 * the header). Best effort: a host without layout boxes leaves it alone.
 */
export function centrePopupOver(popup: HTMLElement, button: HTMLElement): void {
  try {
    if (typeof popup.getBoundingClientRect !== "function") return;
    const parent = popup.offsetParent as HTMLElement | null;
    // A fixed popup has no offset parent, and its left is already in
    // viewport coordinates (`#3417`: Fetch's menu and since prompt with
    // the bar in the header). Returning here left a stale inline left
    // from an earlier bottom opening standing across the move.
    const position = popup.ownerDocument?.defaultView?.getComputedStyle?.(popup)?.position;
    if (parent === null && position !== "fixed") return;
    if (parent !== null && typeof parent.getBoundingClientRect !== "function") return;
    const buttonRect = button.getBoundingClientRect();
    const popupRect = popup.getBoundingClientRect();
    if (!Number.isFinite(popupRect.width) || popupRect.width <= 0
      || !Number.isFinite(buttonRect.left) || !Number.isFinite(buttonRect.width)) return;
    const viewportWidth = popup.ownerDocument?.documentElement?.clientWidth ?? popupRect.right;
    const left = centredPopupLeft(
      buttonRect.left + buttonRect.width / 2,
      popupRect.width,
      viewportWidth,
    );
    const parentLeft = parent === null ? 0 : parent.getBoundingClientRect().left;
    popup.style.right = "auto";
    popup.style.left = `${left - parentLeft}px`;
  } catch {
    // A host that cannot measure keeps the stylesheet's placement.
  }
}
