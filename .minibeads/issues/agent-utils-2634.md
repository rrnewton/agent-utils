---
title: 'vibe-talk-docs-github-fetch-502: clicking a document on a standalone deployment gets a front-end 502 instead of vibe-talk''s own error'
status: closed
priority: 0
issue_type: bug
labels:
- vibe-talk
- documents
assignee: mu-docs502
created_at: 2026-11-30T21:16:00-05:00
updated_at: 2026-12-02T17:00:00-05:00
closed_at: 2026-12-01T12:11:00-05:00
---

# Description

Owner report (2026-11-30, standalone open-source vibe-talk deployment, exact host and front end unknown and not needed for the fix): clicking Documents / a document fails with "Could not load this document from github.com: the proxy or tunnel in front of vibe-talk answered HTTP 502 with its own error page, not vibe-talk's answer. vibe-talk may have been too slow fetching it, or may not be running. Try again."

That wording is the page's front-end case: whatever fronts the deployment answered, vibe-talk did not. Two server facts make that the expected outcome today when the GitHub fetch is slow:

- The document fetch deadline is 45 s (`FETCH_DEADLINE` in the documents service, from `#2241`). That is under the 60 s / 100 s figures its comment cites, but over shorter common tunnel and proxy timeouts, so a front end with a shorter timeout answers its own 502 before vibe-talk's own 504 can arrive.
- The GitHub fetcher honours only the `[documents] https_proxy` file setting. It never reads the standard `HTTPS_PROXY` / `NO_PROXY` environment the server runs with, so on a host whose only egress is a forward proxy, a deployment that set the environment (the usual way) but not the file setting fetches direct, stalls, and again loses the race to the front end.

Related: `#2241` (the 45 s deadline, the connect timeout, and the page's front-end/vibe-talk distinction), `#1980` (specific server reasons on the page).

# Design

- Proxy: the GitHub fetcher builds its client from the shared client builder the other outbound clients use, so the server environment's proxy handling (including `NO_PROXY`) applies as it does elsewhere. The `[documents] https_proxy` file setting still wins when set. No host names or proxy addresses are hard-coded; values come only from configuration or the environment.
- Deadline: the document-fetch total deadline drops to at most 20 s, with the value and its reasoning named at the constant (under common tunnel/proxy timeouts, long enough for a normal GitHub raw fetch), and the connect timeout stays under it. A slow or hung fetch then returns vibe-talk's own clear error inside the front end's window.
- Messages: vibe-talk's own fetch error names its cause distinctly: no proxy configured (when a direct fetch fails or stalls and no proxy is set), GitHub unreachable through the configured route, or timed out after the deadline. Each cause is its own sentence, never collapsed into one generic failure.
- Page: the front-end wording no longer blames the tunnel alone. It says there was no answer from vibe-talk in time and the proxy or tunnel in front of it gave up, keeping the front-end/vibe-talk distinction (`data-source`) so the two cases stay tellable apart.
- Tests: fixtures only, never a live fetch. A hung upstream returns vibe-talk's own error inside the front end's window; a refused proxy, an unreachable GitHub fixture, and a hung fixture each produce their own message; the proxy tests cover the environment proxy used, `NO_PROXY` honoured, and the file setting overriding the environment. Waits are event/condition based with generous backstops, no wall-clock budgets.

# Acceptance Criteria

- With a fixture upstream that hangs and a local front proxy with a short timeout in front of the real server, the load on the pre-fix code ends as the front proxy's 502 (red), and after the fix ends as vibe-talk's own JSON error naming the timeout, inside the front end's window (green).
- `HTTPS_PROXY` from the server environment routes GitHub document fetches through that proxy; `NO_PROXY` hosts bypass it; `[documents] https_proxy` overrides the environment.
- The fetch deadline constant is at most 20 s, named with its reasoning; the connect timeout is under it.
- The three causes (no proxy configured, GitHub unreachable, timed out) produce three distinct, cause-naming messages from vibe-talk itself.
- The page's front-end case says no answer came from vibe-talk in time and the proxy or tunnel gave up; vibe-talk's own case keeps its cause; the two remain distinguishable. New screenshots of the changed wording, light and dark, phone and desktop, if the page text changes.
- An operator diagnosis (in the landing report): how to tell a down service from a hanging fetch on any standalone deployment — service health, a local load bypassing the tunnel, and a timed fetch of the same document direct versus through the proxy — with copy-pasteable commands naming no specific host.

# Notes

Local fixtures only. Never touch a live deployment or make a live-server request, and never fetch from github.com in tests. The deployment's location is unknown (the owner was asked and has not answered); the fix must not depend on it.

## Resolution

Landed on main as 1a95c78e (`vibe-talk: answer a stalled document fetch before the front end can`, replay of the gated 9cc5017a4). The owner-priority path-selected gate on 9cc5017a4 passed (265 steps), and the `--all` follow-up gate on the same tree passed.

What changed: the GitHub documents fetcher builds from the shared egress client builder; configuration resolves `[documents] https_proxy` else the server environment's standard proxy variables, the file setting winning, with `NO_PROXY` honoured. The fetch deadline drops from 45 s to 15 s (connect 5 s), so vibe-talk answers its own error inside a front end's window. That error names its cause: no proxy configured, GitHub unreachable through the configured proxy, or timed out after 15 s. The page's front-end case now says there was no answer from vibe-talk in time and the proxy or tunnel in front of it gave up, keeping the two cases distinguishable.

Not verified: the owner's own deployment (its location is unknown and it was never touched). The deploy waits in the certificate batch.

Follow-up candidate (not part of this fix): the advisory design review found the documents list's broken-row reason is clipped mid-word on phone widths with no ellipsis and no reachable full text (UI rule R6; the GitHub-500 row reason). It predates this change — the changed reader wording wraps in full — and wants its own issue if the owner wants it fixed.

2026-12-02: the fix (1a95c78e5, above) is live on the team's vibe-talk instance since 4:56 PM ET 2026-12-02 (release d1bcbd04, deploy acf78340 -> d1bcbd04; liaison verified).
