// Observed connectivity (`#2730 vibe-talk-navigator-online-not-trusted`): whether the server has
// actually answered lately, as opposed to what the browser believes (`navigator.onLine`). A phone
// can report offline while the server answers, so the browser's word is never consulted here: the
// page starts online, only a request that never reached the server (a failed fetch) marks it
// offline, and any answer at all — a read, a write, even an HTTP error — marks it online at once.

/** The page's observed connection, and the word every `online()` wiring reads. */
export interface Connectivity {
  online(): boolean;
  /** A request reached the server and got an answer of any kind. */
  noteOnline(): void;
  /** A request never reached the server. */
  noteOffline(): void;
  /** Hear each change of the observed state, and each success while already online. */
  subscribe(listener: (online: boolean) => void): void;
}

/** Observed connectivity, online until a real failure says otherwise. */
export function createConnectivity(): Connectivity {
  let observed = true;
  const listeners = new Set<(online: boolean) => void>();
  const hear = () => { for (const listener of [...listeners]) listener(observed); };
  return {
    online: () => observed,
    noteOnline() {
      observed = true;
      hear();
    },
    noteOffline() {
      if (!observed) return;
      observed = false;
      hear();
    },
    subscribe(listener) { listeners.add(listener); },
  };
}
