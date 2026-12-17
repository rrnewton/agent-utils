// The visible viewport, calibrated (`#3302 iphone-keyboard`).
//
// Chrome measures `getBoundingClientRect()` against the layout viewport, so a
// pan of the visual viewport doesn't move a rect. WebKit on iOS measures rects
// against the visible content rect by default — its commit 307378@main added a
// site quirk precisely because that default put one site's menus in the wrong
// place — so the same pan moves every rect with it. Code that compares a rect
// with `offsetTop + height` is therefore right in Chrome and out by exactly the
// pan on an iPhone, which is how the composer came to rest under the keyboard.
//
// This module owns the arithmetic so nothing else has to know which model it's
// in. The root element's rect says which: Chrome leaves it at minus the
// document scroll, WebKit at minus the scroll and the pan together. The visible
// top in rect coordinates is `offsetTop + rootRect.top + scrollY`, which comes
// out as `offsetTop` in Chrome and as zero in WebKit, with no user-agent branch
// and no trust in `pageTop`, which the engines also disagree about.
//
// CSS positioning is a different space again, and the conversions live here too:
// a fixed element counts from the layout viewport's top, an absolutely
// positioned one from the document's.

/** The visual viewport, as far as calibration reads it. */
export interface VisualViewportLike {
  readonly height: number;
  readonly width?: number;
  readonly offsetTop?: number;
  readonly offsetLeft?: number;
  readonly pageTop?: number;
  readonly scale?: number;
}

/** What calibration needs: the viewport, where the root's rect sits, and the document's scroll. */
export interface ViewportMeasure {
  readonly viewport: VisualViewportLike | null;
  readonly rootTop: number;
  readonly rootLeft?: number;
  readonly scrollY: number;
  readonly scrollX?: number;
  /** The initial containing block's height (`clientHeight`), which `innerHeight` may disagree with. */
  readonly clientHeight: number;
  readonly clientWidth?: number;
  readonly innerHeight?: number;
}

/** The visible band, in rect coordinates, with the offsets that convert out of them. */
export interface VisibleBand {
  /** Top of what's visible, measured the way a rect is. */
  readonly top: number;
  /** Foot of what's visible, the same way: the keyboard's top while it's up. */
  readonly bottom: number;
  readonly left: number;
  readonly right: number;
  readonly height: number;
  readonly width: number;
  /** Safari's pan, kept for the readout and for callers that place in CSS. */
  readonly panTop: number;
  readonly panLeft: number;
  readonly rootTop: number;
  readonly rootLeft: number;
  /** The initial containing block's height, for a `bottom` counted up from its foot. */
  readonly containingHeight: number;
}

function finite(value: unknown, fallback = 0): number {
  return typeof value === "number" && Number.isFinite(value) ? value : fallback;
}

/** Calibrate the visible band from a measure. Pure, so both engines' models are unit-checked. */
export function calibrateVisibleBand(measure: ViewportMeasure): VisibleBand {
  const viewport = measure.viewport;
  const layout = finite(measure.innerHeight) || finite(measure.clientHeight);
  const height = viewport && finite(viewport.height) > 0
    ? (layout > 0 ? Math.min(finite(viewport.height), layout) : finite(viewport.height))
    : layout;
  const width = viewport && finite(viewport.width) > 0
    ? finite(viewport.width)
    : finite(measure.clientWidth);
  const panTop = viewport ? finite(viewport.offsetTop) : 0;
  const panLeft = viewport ? finite(viewport.offsetLeft) : 0;
  const rootTop = finite(measure.rootTop);
  const rootLeft = finite(measure.rootLeft);
  const top = panTop + rootTop + finite(measure.scrollY);
  const left = panLeft + rootLeft + finite(measure.scrollX);
  return {
    top,
    bottom: top + height,
    left,
    right: left + width,
    height,
    width,
    panTop,
    panLeft,
    rootTop,
    rootLeft,
    containingHeight: finite(measure.clientHeight) || finite(measure.innerHeight) || height,
  };
}

/** A rect-coordinate y as a `top` for a fixed element, whose block is the layout viewport. */
export function fixedTopFromRect(band: VisibleBand, y: number): number {
  return y - band.top + band.panTop;
}

/** A rect-coordinate x as a `left` for a fixed element. */
export function fixedLeftFromRect(band: VisibleBand, x: number): number {
  return x - band.left + band.panLeft;
}

/** A rect-coordinate y as a `top` for an absolutely positioned element in the document. */
export function documentTopFromRect(band: VisibleBand, y: number): number {
  return y - band.rootTop;
}

/** A rect-coordinate x as a `left` in the document. */
export function documentLeftFromRect(band: VisibleBand, x: number): number {
  return x - band.rootLeft;
}

/**
 * A rect-coordinate y as a `bottom` counted up from the containing block's foot.
 * The block's own height is the base, not `innerHeight`: Safari 27.3 can leave
 * the block taller than the viewport it reports (WebKit bug 332686).
 */
export function documentBottomFromRect(band: VisibleBand, y: number): number {
  return band.containingHeight - documentTopFromRect(band, y);
}

/** Whether a rect stands wholly inside the visible band, vertically. */
export function rectWithinBand(
  band: VisibleBand,
  rect: { readonly top: number; readonly bottom: number },
  slack = 1,
): boolean {
  return rect.bottom > rect.top && rect.top >= band.top - slack && rect.bottom <= band.bottom + slack;
}

/** The window, as far as measuring it reads. */
export interface WindowLike {
  readonly visualViewport?: VisualViewportLike | null;
  readonly document?: { readonly documentElement?: HTMLElement | null } | null;
  readonly scrollY?: number;
  readonly scrollX?: number;
  readonly innerHeight?: number;
}

/** Measure and calibrate in one step, for callers that hold a window. */
export function visibleBand(win: WindowLike | null | undefined): VisibleBand {
  const root = win?.document?.documentElement ?? null;
  const rect = root && typeof root.getBoundingClientRect === "function"
    ? root.getBoundingClientRect()
    : null;
  return calibrateVisibleBand({
    viewport: win?.visualViewport ?? null,
    rootTop: rect ? rect.top : -(finite(win?.scrollY)),
    rootLeft: rect ? rect.left : -(finite(win?.scrollX)),
    scrollY: finite(win?.scrollY),
    scrollX: finite(win?.scrollX),
    clientHeight: finite(root?.clientHeight),
    clientWidth: finite(root?.clientWidth),
    innerHeight: finite(win?.innerHeight),
  });
}
