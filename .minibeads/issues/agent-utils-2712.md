---
title: 'vibe-talk-provenance-viewer-route: a read-only provenance viewer route on its own origin'
status: open
priority: 1
issue_type: feature
assignee: mu-provviewer
created_at: 2026-12-02T08:52:49-05:00
updated_at: 2026-12-02T08:52:49-05:00
---

# Description

Requested by the owner via the originating project's lead (owner emails 1449/1450).

The owner wants to open provenance viewer pages from a phone, through the same certificate-checked front door already used for vibe-talk, then vibe-talk's own token sign-in. The viewer pages and the graph objects they load live under one configured upstream prefix. Today they open only where that upstream is directly reachable; the phone path needs vibe-talk to fetch and serve them instead.

The fetched content is UNTRUSTED: the upstream bucket is written by other teams and their agents and is anonymously readable. Any script in it must never run as vibe-talk's page, where it could read the page's stored token and act through the API as the owner. The route therefore lives on its own isolated origin, and nothing of the upstream is ever served from vibe-talk's origin.

# Design

A read-only proxy route in the vibe-talk server, served from a separate optional listener on its own origin (its own front-door port), never from the main origin:

- GET only. The route mirrors one configured upstream prefix exactly (the demo index, the viewer loader, and the graph objects the viewer fetches from that same prefix). The upstream address is built by the server from configuration plus a validated path suffix — never taken from the request. The query string is never forwarded and never influences the upstream path.
- Configuration only: the upstream host and prefix live in the deployment configuration, with safe defaults — no listener and no route when unset. No upstream address appears in this repository.
- No new credential: the upstream fetch uses only what the server already holds, which is no credential at all. The request sent upstream is built fresh: the caller's cookies, tokens and Authorization header are never forwarded. The server is identified upstream only by its ordinary client user-agent, as the existing server-side fetcher already sends.
- One shared fetch path: the upstream client is built from the same client builder every other outbound client in the server uses, with the same connect and overall deadlines and the same streamed size-cap discipline as the existing document fetcher. No second fetch stack, no document cache, no fetched-byte cache on disk or in memory.
- Path safety: the suffix is matched after normalization — percent-decoded once, then refused when any segment is empty, `.` or `..`, or decodes to contain a separator, a backslash, a control character, or a character outside the allowed set. Traversal in any spelling (encoded, double-encoded, backslash, double slash, query tricks) is refused by name. Redirects are never followed; any redirect answer is a named refusal. Response size is capped, streamed and aborted rather than truncated, from a measured largest real payload plus margin. Served content types come from a fixed allow-list derived from the file extension, because the upstream sends no content type: html, css, js/mjs, json, svg, png, txt, tsv, wasm, and extensionless graph objects as application/octet-stream; everything else is refused by name. HTML responses carry a strict Content-Security-Policy with no unsafe-inline and no unsafe-eval (wasm-unsafe-eval only, which the viewer's own loader requires); graph objects are served so they can never render as a document.
- HTML link rewriting: the demo index links to the viewer with absolute upstream addresses. In HTML responses only, the configured upstream prefix is rewritten to the route prefix so every following fetch comes back through the route; the viewer's own fetches are relative and pass through unchanged. No page script is executed or inspected on the server.
- Phone sign-in on the isolated origin only: a sign-in form whose POST carries the token in its body only (never a URL, a log, or a redirect), checks it with the existing read-token check, and verifies the Origin header. Success sets one cookie whose value is a server-side random session id — not the token — HttpOnly, Secure, SameSite=Lax, scoped to the isolated origin, expiring after a configurable lifetime (12 hours by default). Sessions live in memory: a restart drops them all, and a configuration flag refuses them without a restart. The cookie grants only this route's GETs: it is not a bearer token and opens nothing on the main origin, which serves no part of this route.
- Refusals by name: route disabled, method not allowed, path refused, content type refused, response too large, upstream redirect, upstream timeout, upstream failure, sign-in refused, session refused — each a clear body naming the rule, never echoing a token, a header, or the upstream address.
- Logging: one line per request naming the credential class (never a token or a session id), the path, the status, and the bytes; no bodies and no query strings.

Deployment (outside this change): one new TLS front on one new port in front of the new listener, giving the isolated origin its own hostname through the same certificate-checked front door. Whether that front passes cookies untouched is verified then; if it does not, the fallback is sandboxed HTML responses without allow-same-origin, reported for review before use — never allow-same-origin.

# Acceptance Criteria

- With the route unconfigured, no provenance listener exists; with it configured, GET of the demo index, the viewer loader files, and graph objects through the isolated origin returns the upstream bytes, and HTML links that named the upstream now name the route.
- Every non-GET method, every path outside the configured prefix, and every traversal spelling (dot segments, encoded dot or separator, backslash, double slash, double encoding, query tricks) is refused by name, and no refusal reaches the upstream.
- A test upstream records that it received no Cookie, no Authorization and no vibe-talk token header, and the upstream fetch carries no credential of any kind.
- An upstream redirect is refused, never followed; an over-cap response is aborted, never served truncated; a stalled upstream ends in the named timeout refusal.
- Only allow-listed content types are served, with the derived type, nosniff, no-store, and the strict CSP on HTML; a graph object is served as octet-stream and cannot render as a document.
- The session cookie opens only the isolated route's GETs: presented to the main origin it opens nothing, and on the isolated origin any other path answers the named not-found refusal. The token appears in no URL, log line, redirect, cookie value, or response.
- Sign-in POSTs without a matching Origin are refused; expired, revoked, and post-restart sessions are refused.
- Nothing fetched is written to disk; no write path exists; each request leaves exactly one log line without bodies or tokens.
- All proxy tests run against local fixtures only (a loopback fake upstream); no test or gate fetches the real upstream.
- Responses from vibe-talk's main origin never contain fetched upstream bytes.

# Notes

Security-sensitive: a cold security review runs beside the gate. The isolation, session, content-type, cap and CSP decisions above were each ruled on separately before code; the two that changed the original shape are recorded here: the route moved from the main origin to its own origin because fetched scripts are untrusted, and the content-type list was widened from first proposal because the viewer's loader itself needs css/js and its graph objects are extensionless bytes.

Sizes behind the cap, measured read-only before code: the largest single graph block in the walked graphs is 262,144 bytes and the largest index-linked static file is 329,886 bytes; the default cap is 1 MiB.

Not in scope: deployment of the new front-door port (waits for the owner's refreshed certificate), any vibe-talk page change, and any change to the upstream content.
