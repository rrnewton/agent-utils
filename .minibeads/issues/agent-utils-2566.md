---
title: 'agent-teams-escape-visible: rendered team messages silently alter body lines that look like headers'
status: closed
priority: 1
issue_type: bug
labels:
- agent-teams
- transport
created_at: 2026-11-29T10:40:00-05:00
updated_at: 2026-12-04T04:27:29.000000000+00:00
closed_at: 2026-12-04T04:27:29.000000000+00:00
---

# Description

When a received team message is rendered for its reader, every body line whose trimmed start is a bracket, or that opens a reply block, is indented by two spaces. The indent is deliberate: a body must not be able to forge a sender header, a team-message header, or a reply header for the receiving agent. The defect is that the alteration is silent: nothing in the rendered message says lines were changed, how many, or how, and the reader has no byte-exact way back to the body as sent.

A byte-exact relay of many hash-tagged parts arrived with over a hundred altered lines and had to be repaired by hand at the receiver. The governing rule is that transport never silently drops, holds, or alters a message: warn and deliver. An anti-forgery escape that the reader cannot see or undo violates that rule even though the escape itself is wanted.

The same indent rule is implemented in more than one rendering path, so the paths can drift: the direct render, the relay and mirror renders, and the raw unverified-post render each decide for themselves which lines to indent.

# Design

- Keep the anti-forgery property: in every rendered form, no body line may be mistakable for a sender header, a team-message header, or a reply block header.
- Make the escape visible: whenever a body is rendered with escaped lines, the rendered message states how many lines were escaped and how, adjacent to the message header, so a reader knows the shown text is not byte-exact and knows the exact undo.
- Make the escape reversible: the receiver can obtain the stored body byte-for-byte, for example with a dedicated read command naming the message identifier that prints the stored body or writes it to a file, and that refuses by name when the stored body is gone. Rendering the body inside a delimiter that a header cannot escape is an acceptable alternative only if it is equally byte-exact for arbitrary bodies.
- Use one shared escape function on every path that renders a team body (direct, relay, and mirror), so the rule, the count, and the wording cannot drift between paths.
- The visible relay preview may stay a preview only where the authoritative full body travels with it unchanged; any path without such an unchanged copy follows the same visible-and-reversible rule.

# Acceptance Criteria

- A body containing lines that begin with a bracket, lines that open each reply-block form, and ordinary lines round-trips byte-for-byte through the raw read: its hash after retrieval equals its hash as sent.
- The rendered form of such a body still cannot forge a header: no rendered body line is mistakable for a sender, team-message, or reply header, and the existing forged-header delivery tests stay green.
- The rendered form states the number of escaped lines and the escape used whenever at least one line was escaped, and states nothing extra when none was.
- Every rendering path (direct, relay, mirror, and the raw unverified-post render) uses the one shared escape function and the same visible notice.
- The raw read refuses by name when the stored body for the named identifier is gone, rather than printing an altered or empty body.

# Notes

The serve fence check relies on the teams file being correct (its sender-to-host routing is now security-relevant, since a fence may name only namespaces routed to the authenticated host).

Privacy leftovers found in the review of the late-parts fixes, not changed here (a cleanup can be its own issue): builds before this change wrote a backup copy `<id>.json.<stamp>` beside an assembly file at every save, so `relay/body-parts/` can still hold old message texts; `relay/quarantine.json` and the other relay JSON files keep a backup copy per write; and an UNVERIFIED delivery of a text over 32 KiB saves the full text under `relay/raw-posts/` before each attempt, including a refused one that its assembly retries. Also left for follow-ups: the quarantine keeps at most 512 posts and drops the oldest without a notice; an agentctl watcher built before this change lists the new orphan-parts-refused-notice as a refusal, not an alarm; and the per-part told record of held orphans is keyed by part number only, so a second, different text for the same part number is not told again. Rolling back to a build without this change loses held orphan texts on records that have an envelope once they are idle for 24 hours (those builds never read orphans on such a record). Reserved as #2769: the confirmed unparseable path treats a possibly-submitted hand-over as a refusal and quarantines the post, so a later retry can type it twice (also on main before this change).

Reported 2026-11-29. Related: the warn-and-deliver rule for relay checks, under which a body that differs from its signed hash is delivered as received with a warning and never held.

## Resolution

[claude-opus-5-5 cl-teamsraw2] Landed on main as 63a902067 (17 commits, 574978849..63a902067), gated as a55456b27 (full selection, pass, 2026-12-04). The first commit (by an earlier lane) makes the escape visible and reversible: one shared escape function for the direct, relay, mirror and raw unverified renders, a counted `[escaped: ...]` line under the header, and `agent-teams body ID` for the byte-exact stored body, refusing by name when it is gone. The next ten (the same lane) and the last six (this lane) harden what review found in the relay's handling of messages sent in parts, under the no-lossy-transport rule: a late part's text has exactly one keeper (its record retrying with backoff, the quarantine, or a parked file); dismissed parts stay settled; a refused or failed hand-over is retried with backoff and told from the third attempt; possibly-delivered and unsettled parts are told truthfully and never retyped; a record still holding parts 7 days after its first post is parked in `relay/parked-parts/` with a notice; a write that fails after a hand-over is logged, never retried; older builds' quarantine entries are settled on the first sweep; every removal from the quarantine closes its alarm.

The acceptance criteria are covered by the existing tests the earlier lane named (cli_e2e body round-trip through the ledger copies, model_harness forged-header and escaped-line cases, relay_e2e raw unverified render); this lane did not re-audit each criterion line by line, and its own 47 unit tests cover the late-parts changes.

Follow-ups, not part of this issue: #2677 (loss windows in deliver_whole and deliver_partial, from before this change), #2766 (hook-inbox teams never see late or UNVERIFIED parts), #2769 (a possibly-submitted hand-over on the unparseable path is treated as a refusal), and the privacy leftovers listed above.
