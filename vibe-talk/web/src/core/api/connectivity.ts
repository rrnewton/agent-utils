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
  /** Hear each observed answer, with whether it changed the state. */
  subscribe(listener: (online: boolean, changed: boolean) => void): void;
}

/** Observed connectivity, online until a real failure says otherwise. */
export function createConnectivity(): Connectivity {
  let observed = true;
  const listeners = new Set<(online: boolean, changed: boolean) => void>();
  const hear = () => { for (const listener of [...listeners]) listener(observed, true); };
  return {
    online: () => observed,
    noteOnline() {
      const changed = !observed;
      observed = true;
      for (const listener of [...listeners]) listener(observed, changed);
    },
    noteOffline() {
      if (!observed) return;
      observed = false;
      hear();
    },
    subscribe(listener) { listeners.add(listener); },
  };
}
