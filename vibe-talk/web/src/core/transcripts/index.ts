// Agent transcripts (`#1608 agent-transcripts-timeline`, design
// 2026-11-03 Owner 101): the Transcripts view's own copy — the index of
// classed agent-day trace threads and the pure shaping the view draws.
// Transcripts never enter the raw feed and never get a thread name; here
// they are only ever `agent · day`.

/** One classed transcript thread, as `GET /api/v1/transcripts` serves it. */
export interface TranscriptThread {
  channel: { id: string };
  thread_id: string;
  agent: string;
  team?: string | null;
  day: string;
  source: string;
}

/** The row's words: `agent · day`, factual and stable — never a slug. */
export function transcriptLabel(row: TranscriptThread): string {
  return `${row.agent} · ${row.day}`;
}

/** Index order: newest day first, then agent, then thread id. */
export function sortTranscripts(rows: TranscriptThread[]): TranscriptThread[] {
  return [...rows].sort((a, b) =>
    b.day.localeCompare(a.day)
    || a.agent.localeCompare(b.agent)
    || a.thread_id.localeCompare(b.thread_id));
}

/** The scoped search inside Transcripts: agent, day, or team words. */
export function filterTranscripts(rows: TranscriptThread[], query: string): TranscriptThread[] {
  const words = query.toLowerCase().split(/\s+/).filter((word) => word !== "");
  if (words.length === 0) return rows;
  return rows.filter((row) => {
    const hay = `${row.agent} ${row.day} ${row.team || ""}`.toLowerCase();
    return words.every((word) => hay.includes(word));
  });
}

/**
 * The fixed trace-root title (`<agent> main session trace, YYYY-MM-DD ET`),
 * as the server classes it (`#1608`, design 2.1). A root whose whole text
 * is this is a transcript root even on a copy that carries no class.
 */
const TRACE_ROOT_TITLE = /^\S+ main session trace, \d{4}-\d{2}-\d{2} ET$/;

/** The parts of a message or summary this module reads. */
export interface TranscriptMark {
  content?: string;
  thread?: { class?: unknown; is_root?: boolean; id?: unknown } | null;
  class?: unknown;
}

/**
 * Whether a message belongs to an agent transcript thread (`#1886
 * vibe-talk-transcripts-view` part A): its thread record is classed, or it
 * is a root whose whole text is the fixed trace title. Such a message
 * never enters the raw feed's store, on any path that brings it — a page
 * read, the live stream, or the device's saved copy. Its home is the
 * Transcripts view, which reads it from the transcripts routes instead.
 */
export function isTranscriptMessage(message: TranscriptMark): boolean {
  if (!message || typeof message !== "object") return false;
  if (message.thread && message.thread.class) return true;
  if (message.thread && message.thread.is_root === true && typeof message.content === "string") {
    return TRACE_ROOT_TITLE.test(message.content.trim());
  }
  return false;
}

/** Whether a thread summary is a transcript thread (its class says so). */
export function isTranscriptSummary(summary: TranscriptMark): boolean {
  return Boolean(summary && typeof summary === "object" && summary.class);
}

/** One chunk of a transcript day, as a day answer carries it. */
export interface TranscriptChunk {
  id: string;
  timestamp: string;
}

/** A day answer's windowing facts (`#1886` part B). */
export interface TranscriptWindow<Chunk extends TranscriptChunk> {
  messages?: Chunk[];
  has_more?: boolean;
  next_before?: string | null;
  /** The day's class is not known yet (`#3203`): no rows or cursors are carried. */
  classification_pending?: boolean;
}

/** Chunks in reading order: oldest first, by timestamp then id. */
export function sortChunks<Chunk extends TranscriptChunk>(chunks: Chunk[]): Chunk[] {
  return [...chunks].sort((a, b) =>
    (Date.parse(a.timestamp) || 0) - (Date.parse(b.timestamp) || 0)
    || String(a.id).localeCompare(String(b.id)));
}

/**
 * Merge a freshly read window into the chunks a day already holds
 * (`#1886` part B): no chunk stands twice, and the order is reading
 * order. A newest window brings what arrived since; an older window
 * prepends what lies further back. Either way the held chunks in
 * between are kept, so a reader's place is never rebuilt under them.
 */
export function mergeChunks<Chunk extends TranscriptChunk>(held: Chunk[], window: Chunk[]): Chunk[] {
  const byId = new Map<string, Chunk>();
  for (const chunk of held) byId.set(String(chunk.id), chunk);
  for (const chunk of window) byId.set(String(chunk.id), chunk);
  return sortChunks([...byId.values()]);
}

/** Whether `chunk` is in `chunks`. */
export function chunkHeld<Chunk extends TranscriptChunk>(chunks: Chunk[], id: string): boolean {
  return chunks.some((chunk) => String(chunk.id) === String(id));
}

/** Whether a chunk's text holds every word of `query` (the day search). */
export function chunkMatches(text: string, query: string): boolean {
  const words = query.toLowerCase().split(/\s+/).filter((word) => word !== "");
  if (words.length === 0) return true;
  const hay = text.toLowerCase();
  return words.every((word) => hay.includes(word));
}

/**
 * Where the reader was in a transcript day, kept across a reload
 * (`#2153 vibe-talk-transcript-view-reload-and-scroll`): which day, the
 * chunk their eye was on, and its offset from the scroller's top — a
 * message anchor, never a pixel scroll offset, the way the channel's
 * saved place is (`#189 restore-ui-state`). `thread: ""` is the index.
 */
export interface TranscriptPlace {
  channel: string;
  thread: string;
  anchor: string | null;
  atNewest: boolean;
  offset: number;
}

/** Whether `place` is a sound transcript place (storage is a boundary). */
export function validTranscriptPlace(place: unknown): place is TranscriptPlace {
  const held = place as Record<string, unknown> | null;
  return held !== null && typeof held === "object" &&
    typeof held.channel === "string" && typeof held.thread === "string" &&
    (held.anchor === null || typeof held.anchor === "string") &&
    typeof held.atNewest === "boolean" && Number.isFinite(held.offset);
}

/**
 * The anchor chunk for a scroller at `scrollTop`: the first chunk whose
 * bottom is below the scroller's top edge, with its top's offset from
 * that edge. Null where no chunk reaches the edge. Pure geometry, so
 * the keep is testable without a browser.
 */
export function pickAnchor(
  chunks: readonly { id: string; top: number; bottom: number }[],
  scrollTop: number,
): { id: string; offset: number } | null {
  for (const chunk of chunks) {
    if (chunk.bottom > scrollTop) return { id: chunk.id, offset: chunk.top - scrollTop };
  }
  return null;
}
