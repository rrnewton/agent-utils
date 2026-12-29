// app (`#624 voice-page-modularity`, plan step 17): the composition root — the ordered boot
// and, in the final entry step, the page's construction itself. Its public interface.

export { createApplication } from "./application.ts";
export type { Application, ApplicationPorts, MountThunk, Mounted, NamedStartAct, StartAct, StartFailure } from "./application.ts";
export { createKeyboardComposition } from "./keyboard.ts";
export type { KeyboardColumn, KeyboardComposition, KeyboardCompositionDependencies, KeyboardFoldEntry, KeyboardMessage, KeyboardReadMark, KeyboardSideColumn } from "./keyboard.ts";
export { createServerAccess } from "./server.ts";
export type { ServerAccess, ServerAccessDependencies } from "./server.ts";
export * from "./guards.ts";
export { mountPostFactoLabels } from "./postfactolabels.ts";
export type { PostFactoLabels, PostFactoLabelsDependencies, ServedLabelState } from "./postfactolabels.ts";
export { mountRenderStamp } from "./renderstamp.ts";
export type { FlatRender, RenderStamp, RenderStampDependencies } from "./renderstamp.ts";
