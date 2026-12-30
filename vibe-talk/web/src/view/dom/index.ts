// The page's DOM primitives: small walks and, in time, the shell's typed element lookup. Its public
// interface. `#624 voice-page-modularity`, plan step 16.

export { childByClass, nodeWithin, replyRowOf, shownNode } from "./tree.ts";
export { dressSystemMark, systemChip } from "./systemchip.ts";
export { firstMeaningfulVisible, MEANINGFUL_VISIBLE_PX } from "./firstvisible.ts";
export { centrePopupOver, centredPopupLeft } from "./popup-position.ts";
export { elementIn, focusLost, focusMinimally, setFocusReveal } from "./shell.ts";
export type { FocusReveal } from "./shell.ts";
export type { ElementById } from "./ids.ts";
export { classWords, setClassWord } from "./classes.ts";
export { sayingNodes, setAttributeIfChanged, setClassNameIfChanged, setHiddenIfChanged, setTextIfChanged, tagNameOf } from "./changes.ts";
export { UNTYPED_INPUTS, answersEnter, isLink, isTextField, keepsOwnKeys, pressedBySpace, scrollsItself } from "./targets.ts";
export { copyText, copyThroughTextarea, createPendingCopy } from "./clipboard.ts";
export { createOncePerFrame } from "./frames.ts";
export type { FrameScheduler, OncePerFrame } from "./frames.ts";
export type { PendingCopy, TextClipboard } from "./clipboard.ts";
export { createListening } from "./listening.ts";
export { CHIPS_FOOT_CONSUMERS, GEOMETRY_CONSUMERS, createGeometry } from "./geometry.ts";
export type { Geometry, GeometryDependencies, GeometryName } from "./geometry.ts";
export { insertSanitizedHtml } from "./html.ts";
export type { Listening, SizeWatcher, SizeWatching } from "./listening.ts";
export { foldSectionKeys, foldSectionsByHeading, openSectionKeys, setAllSections } from "./collapse.ts";
export { calibrateVisibleBand, documentBottomFromRect, documentLeftFromRect, documentTopFromRect, fixedLeftFromRect, fixedTopFromRect, rectWithinBand, visibleBand } from "./viewport.ts";
export type { VisibleBand, VisualViewportLike, ViewportMeasure, WindowLike } from "./viewport.ts";
