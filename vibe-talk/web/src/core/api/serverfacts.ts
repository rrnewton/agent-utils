// What the server has said about itself (`#457 settings-server-side`, `#528 thread-card-markdown-and-cap`,
// `#624 voice-page-modularity`, moved from the legacy script into core/api): the scope it saw on the saved
// token, whether it names threads, whether its `/client-config` has answered in this page (as opposed to the
// saved shell standing in), and the page build it last said it serves. What each changes is the page's.

/** The facts' commands and questions. */
export interface ServerFacts {
  /**
   * `read` or `write`: the scope the server saw on the saved token. Null from an older server that does not
   * say, which keeps the old behaviour of asking and reading the refusal.
   */
  tokenScope(): "read" | "write" | null;
  /** Take the scope client-config said (`token_scope`): anything but `read` or `write` is none. */
  setTokenScope(said: unknown): void;
  /** Whether this server names threads (`thread_names_supported`): whether a summary may be on its way. */
  threadNames(): boolean;
  setThreadNames(on: boolean): void;
  /**
   * Whether this server understands system messages (`system_messages_supported`, `#3469`):
   * it classes its own infrastructure and takes `include_system` on its reads. Server-wide
   * rather than per provider, as thread names are, and absent means false, so an older
   * server needs no special case.
   */
  systemMessages(): boolean;
  setSystemMessages(on: boolean): void;
  /** Whether Discuss can run here (`discuss_available`): a direct LLM summarizer is configured. */
  discussAvailable(): boolean;
  setDiscussAvailable(on: boolean): void;
  /** Whether WTF glossary lookup can run here (`glossary_available`, #2156). */
  glossaryAvailable(): boolean;
  setGlossaryAvailable(on: boolean): void;
  /** Whether `/client-config` has answered in this page. */
  configApplied(): boolean;
  /** `/client-config` has answered. */
  markConfigApplied(): void;
  /**
   * The deployment's internal link hosts (`internal_link_hosts`, `#2007
   * vibe-talk-speech-short-links`), or none before client-config has said, or
   * where the deployment configured none: no host is internal then.
   */
  internalLinkHosts(): readonly string[];
  /** Take the internal link hosts client-config said: host names only, settled for matching. */
  setInternalLinkHosts(said: unknown): void;
  /**
   * The answering process's boot identity (`boot_id`, `#2869` leg A), or null before
   * client-config has said, or from an older server that never does: its no-record
   * answers then prove nothing.
   */
  bootId(): string | null;
  /** Take the boot identity client-config said: a non-empty string, or none. */
  setBootId(said: unknown): void;
  /** The page build the server last said it serves (`page_build`), or "" before a read has said. */
  pageBuild(): string;
  /** A read said the server serves `build`: whether that is news, a build said and not the one held. */
  notePageBuild(build: string): boolean;
  /**
   * The credential went (`#3469` review): its scope and the proof client-config
   * made go with it, which stands the draft sync, the visibility refresh and
   * the glossary's lazy loader down at once. What the server is — thread names,
   * system messages, the page build — isn't the credential's, and stays.
   */
  forgetCredential(): void;
}

/** Nothing said yet. */
export function createServerFacts(): ServerFacts {
  let tokenScope: "read" | "write" | null = null;
  let threadNamesSupported = false;
  let systemMessagesSupported = false;
  let discussSupported = false;
  let glossarySupported = false;
  let clientConfigApplied = false;
  let serverPageBuild = "";
  let bootIdentity: string | null = null;
  let linkHosts: readonly string[] = [];

  return {
    tokenScope: () => tokenScope,
    setTokenScope(said) {
      tokenScope = said === "read" || said === "write" ? said : null;
    },
    threadNames: () => threadNamesSupported,
    setThreadNames(on) {
      threadNamesSupported = on;
    },
    systemMessages: () => systemMessagesSupported,
    setSystemMessages(on) {
      systemMessagesSupported = on;
    },
    discussAvailable: () => discussSupported,
    setDiscussAvailable(on) {
      discussSupported = on;
    },
    glossaryAvailable: () => glossarySupported,
    setGlossaryAvailable(on) {
      glossarySupported = on;
    },
    configApplied: () => clientConfigApplied,
    markConfigApplied() {
      clientConfigApplied = true;
    },
    internalLinkHosts: () => linkHosts,
    setInternalLinkHosts(said) {
      if (!Array.isArray(said)) {
        linkHosts = [];
        return;
      }
      const settled: string[] = [];
      for (const entry of said) {
        if (typeof entry !== "string") continue;
        const host = entry.trim().toLowerCase().replace(/^www\./, "").replace(/\.$/, "");
        if (host !== "" && !settled.includes(host)) settled.push(host);
      }
      linkHosts = settled;
    },
    bootId: () => bootIdentity,
    setBootId(said) {
      bootIdentity = typeof said === "string" && said !== "" ? said : null;
    },
    pageBuild: () => serverPageBuild,
    notePageBuild(build) {
      if (!build || build === serverPageBuild) return false;
      serverPageBuild = build;
      return true;
    },
    forgetCredential() {
      tokenScope = null;
      clientConfigApplied = false;
    },
  };
}
