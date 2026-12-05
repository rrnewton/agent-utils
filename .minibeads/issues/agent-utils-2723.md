---
title: 'vibe-talk-summaries-agent-cert-named: an agent certificate in place of the user''s is named in healthz and the summaries banner, not shown as a raw 403'
status: closed
priority: 1
issue_type: feature
assignee: mu-summhealth
labels:
- vibe-talk
- summaries
created_at: 2026-12-03T20:13:00-05:00
updated_at: 2026-12-05T11:05:00-05:00
---

# Description

Summaries authenticate with the client identity file set in `summaries.llm.client_identity_file`. When that path resolves to an agent certificate instead of the user's, the model gateway answers 403. healthz and the summaries banner then show the raw 403 and do not say why.

# Design

- Resolve the configured identity path's link target, and recognise an agent certificate by the configured agent-certificate location.
- Then healthz and the banner say: `summaries blocked: the user certificate is replaced by an agent certificate (link <configured path> -> <target>)`.
- Add a watch alert when that link changes, in either direction.
- Paths come only from configuration; nothing host-specific goes into the repository.

# Acceptance Criteria

- With a fixture config whose identity link points at a fixture agent certificate, healthz and the banner show the named message.
- A link change in either direction raises the watch alert, shown by a test.
- A user certificate leaves healthz and the banner unchanged.

# Notes

Reserved by coordb for this slug; the number is from coordb. Filed 2026-12-03 by cl-flaketriage in the reserved-number batch. Owner priority. Unstaffed.

Staffed 2026-12-03 with mu-summhealth.

Correction, 2026-12-04 (liaison 1682 and 1693; the Description and Design above are
superseded where they conflict): the path premise is out of date. Since 2026-12-02
3:46 PM ET the summariser deliberately points at an agent certificate (the
owner-approved stopgap), and that is what makes summaries work; the 12-02 403 came
from the gateway's agent-identity enforcement requiring agent attributes on the
user certificate. A rule that calls an agent-certificate path blocked would flag
the working setup, so no status is ever keyed on a configured path, link target
or certificate location. The corrected acceptance is keyed on OBSERVED outcomes:

- Summaries: a gateway 403 whose body or reason names the agent-identity
  enforcement makes healthz and the banner say `summaries blocked: the AI
  gateway requires an agent identity for this request`. Other 403, 401 and 5xx
  failures get their own plain categorised reasons, never the raw gateway body.
  A success clears the block. Fixtures hold recorded response shapes only: no
  host, user or token. A flip in either direction logs once, under the
  `summarizer_health` target the deploy watch already greps; no new timer.
- Posting identity: the account the provider already reports (its `identity()`
  answer, learned at startup) is compared with the owner's configured accounts.
  When it is not the owner, the page health banner (the same banner #2720 makes
  dismissible) and a Settings line near the agent link say `Posting as
  <username>, not you` (the banner adds `; messages you send now go out under
  that account`), and healthz and diagnostics name the username AND its id.
  When it is the owner there is no banner and Settings says `Posting as you`.
  A flip logs once; the banner appears or clears on the next client-config
  refresh, with no new timer.
- Posting surfaces, corrected (liaison 1743, superseding the healthz line
  above): the PUBLIC, unauthenticated healthz carries NO username and NO id —
  only the posting standing word (`owner`, `expected`, `other`, `unknown`).
  Username and id stay in diagnostics and in client-config, both behind
  authentication. With `[owner] expected_posting_account` configured, posting
  as that (bot-by-design) account is the `expected` standing: Settings names
  the username, no banner. With no owner account configured at all the
  standing is `unknown`: no banner, and diagnostics alone says no owner
  account is configured. A first observation after a boot that finds the
  account is not the owner's is itself a logged flip.
- Banner shape (liaison 1706): the open banner shows ONE short line
  (`Summaries may be incomplete`, or `Posting as <username>, not you`); the
  full detail — the gateway's plain reason, and ids where the surface carries
  them — sits behind a tap or disclosure in the same banner (R5: status as a
  short line, detail one tap away). The six-line server prose the #2720 design
  review found is not shown in the open banner.

Closed 2026-12-05: landed as b6a3a233952b5c038d53dccde75554723be8a52d on
github/main (owner-priority gate ticket 1796483401250303769-89e51c49, pass,
268 steps). Summaries health is now keyed on observed gateway outcomes: an
agent-identity 403 is named at once on healthz and the banner ("summaries
blocked: the AI gateway requires an agent identity for this request"), a
success clears it, other failures get plain categorised reasons with the raw
gateway body only in server logs, and every flip logs once. The posting
account the provider reports is compared with the owner's accounts and the
expected posting account: the banner and Settings name the username, healthz
carries only the standing word, and diagnostics and client-config name the
username and id behind authentication. The banner shows one short chip per
standing with the full reasons behind its Details disclosure.

Evidence: the split pre-gate runs (whole Rust suite green after the
reset-stream fix; both browser checks green; 61 stills plus the
long-posting-name still, all from the landed tree), the dynamic loopback
evidence (degraded pushed, then cleared by push, on both streams), and the
green gate row above. The first split run's red (the attach frame sent
after a reset frame; a reset stream carried on) was fixed by dropping the
attach standing on reset streams, with stream-frame tests covering it.

Follow-up: #2831 (the summarizer banner), stacked on this change.
