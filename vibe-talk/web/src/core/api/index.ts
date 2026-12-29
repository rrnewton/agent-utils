// The page's requests to its server: the token, the error taxonomy, the contract check and the
// reader's time limit (`#195 send-resilience`). Its public interface. `#624 voice-page-modularity`.

export { CHANNEL_READ_TIMEOUT_MS, createApi, isSystemReadPath } from "./client.ts";
export type { ApiDependencies, ApiPorts, ApiRequestError, ApiRequestOptions, ServerApi, SystemReadsState } from "./client.ts";
export { classifyRefusal, createCredentialSession, credentialStaleError, isCredentialStale, refusalBodyOf, refusalCodeOf } from "./credential.ts";
export type { CredentialCapture, CredentialSession, RefusalKind } from "./credential.ts";
export { SLOW_WORDS, isSlowFailure, providerWords, readableFailure } from "./failures.ts";
export type { FailureFacts } from "./failures.ts";
export { createServerFacts } from "./serverfacts.ts";
export type { ServerFacts } from "./serverfacts.ts";
export { createConnectivity } from "./connectivity.ts";
export type { Connectivity } from "./connectivity.ts";
