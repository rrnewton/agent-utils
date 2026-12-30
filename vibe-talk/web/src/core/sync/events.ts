// Reading a Server-Sent Events stream into frames (`#337 voice-relay-silent` and the channel stream;
// `#624 voice-page-modularity`, moved from the legacy script; plan step 14). Why the page reads the
// stream by hand rather than with `EventSource` is told where the legacy script opens it.

import { refusalCodeOf } from "../api/index.ts";
import type { CredentialCapture, CredentialSession, RefusalKind } from "../api/index.ts";

/** One SSE frame, as fields. */
export interface EventFrame {
  id: string | null;
  event: string;
  data: string;
}

/** A reader of the response body's bytes. */
export interface ByteReader {
  read(): Promise<{ readonly done: boolean; readonly value?: unknown }>;
  cancel?(): unknown;
}

/** Turns bytes into text, holding a character split across chunks while `stream` is set (a `TextDecoder`). */
export interface TextChunkDecoder {
  decode(bytes: unknown, options: { stream: boolean }): string;
}

/**
 * Let go of a stream response nobody is going to read (`#3469` review).
 *
 * A stream that's already being read gets cancelled by {@link readEventStream} at its
 * next chunk, but an open still on the wire when a toggle or a channel change starts
 * the replacement has no reader yet, and the channel stream's fetch carries no abort
 * signal. The connection is held open by design — it's a stream — so returning without
 * this leaves it there for the life of the page, one of a phone's few connections to
 * this server. Cancelling through the reader cancels the body under it, and it isn't
 * awaited for the reason the loop gives: a reader that won't cancel must not keep
 * anything alive.
 */
export function letGoOfStreamBody(body: { getReader?(): ByteReader } | null): void {
  try {
    const reader = body && typeof body.getReader === "function" ? body.getReader() : null;
    if (reader && typeof reader.cancel === "function") {
      Promise.resolve(reader.cancel()).catch(() => {});
    }
  } catch (_error) { /* nothing to let go of */ }
}

/**
 * Hand each Server-Sent Event of `reader` to `onFrame` until the response ends, or `current()` says
 * the stream it belongs to was stopped. Answers `reset` when a frame's handler said the server reset
 * the stream, and `ended` otherwise.
 */
export async function readEventStream(
  reader: ByteReader,
  current: () => boolean,
  onFrame: (frame: EventFrame) => string | void,
  decoder: TextChunkDecoder,
): Promise<"reset" | "ended"> {
  let buffer = "";
  let reset = false;
  const stop = (): "ended" => {
    // Deliberately not awaited and deliberately not fatal: a reader that will not cancel must
    // not keep this loop alive, and the check that got here has already stopped it mattering.
    if (typeof reader.cancel === "function") {
      Promise.resolve(reader.cancel()).catch(() => {});
    }
    return "ended";
  };
  for (;;) {
    const chunk = await reader.read();
    if (!current()) return stop();
    if (chunk.done) {
      return reset ? "reset" : "ended";
    }
    buffer += decoder.decode(chunk.value, { stream: true });
    // An SSE event ends at a blank line. Anything after the last one is a partial frame and stays
    // in the buffer — a chunk boundary falls wherever the network puts it, not where a message
    // ends.
    let at = buffer.indexOf("\n\n");
    while (at >= 0) {
      // Asked again for every frame (`#3469` review), not only for every chunk: one chunk
      // can hold a whole burst, and a frame in it — a synced toggle above all — can end
      // this generation and start its replacement. The frames behind that one belong to
      // a stream nobody follows any more, drawn under the old flag, and handing them over
      // would put hidden rows back and move the replacement's cursor with their ids.
      if (!current()) return stop();
      if (onFrame(parseEventFrame(buffer.slice(0, at))) === "reset") reset = true;
      buffer = buffer.slice(at + 2);
      at = buffer.indexOf("\n\n");
    }
  }
}

/**
 * One SSE frame, as fields.
 *
 * Lines beginning with a colon are comments — which is what a keep-alive is — and produce a frame
 * with no data, so the caller ignores it without needing to know that.
 */
export function parseEventFrame(text: string): EventFrame {
  const frame: EventFrame = { id: null, event: "message", data: "" };
  for (const raw of text.split("\n")) {
    const line = raw.replace(/\r$/, "");
    if (!line || line.startsWith(":")) {
      continue;
    }
    const colon = line.indexOf(":");
    const field = colon < 0 ? line : line.slice(0, colon);
    let value = colon < 0 ? "" : line.slice(colon + 1);
    if (value.startsWith(" ")) {
      value = value.slice(1);
    }
    if (field === "id") {
      frame.id = value;
    } else if (field === "event") {
      frame.event = value;
    } else if (field === "data") {
      frame.data = frame.data ? `${frame.data}\n${value}` : value;
    }
  }
  return frame;
}

/**
 * A stream attach the server refused, taken by the credential session the REST
 * client uses (`#3469` review). Both streams used to turn any non-OK status into
 * a retryable error, so a reconnect that met the 401 and then lost the connection
 * left the old rows standing as offline — the exact shape the central refusal was
 * meant to close, arriving by the other transport. The body is read only here,
 * where nothing was going to stream from it; a double without `text` names no
 * code, and no code is no refusal of the credential.
 */
export async function streamRefusal(
  response: { readonly status: number; text?(): Promise<string> },
  credential: CredentialSession,
  capture: CredentialCapture,
): Promise<RefusalKind | null> {
  let code: string | null = null;
  if (typeof response.text === "function") {
    try {
      code = refusalCodeOf(await response.text());
    } catch (_error) {
      // A body that won't read names no code of the server's.
    }
  }
  return credential.refuse(capture, response.status, code);
}
