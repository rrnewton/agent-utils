---
title: 'restore-epoch-message-ids: a user-manager restart sends its own restore messages'
status: closed
priority: 2
issue_type: bug
labels:
- agentctl
created_at: 2026-12-13T19:55:37+00:00
updated_at: 2026-12-13T19:55:37+00:00
closed_at: 2026-12-13T19:55:37+00:00
---

# Description

[spacecraft-preview] A restore epoch is the kernel boot plus the systemd
user manager running in it (#1405 restore-epoch-manager-restart), and a
user-manager restart in the same boot restores for real. Its messages
did not. The coordinator notice was `restore-BOOT8`, and the bridge
summary, catch-up and resume brief were the boot prefix, kind and name,
although the epoch was in scope at every caller and only `boot_id` was
passed. An existing message ID is answered before supersede keys run,
so the earlier epoch answered for the new one: a delivered notice
reported `delivered` for text never sent, a pending or proven-not
failed item drained or requeued the old text, and a cancelled item
refused the new text. That defeats the supersede contract (#1372) on
exactly the restart the epoch exists for.

No unusual staging was needed. The bridge queue is not archived by the
coordinator's revive, a live, skipped or promoted coordinator keeps
its queue, and revived lanes carry pending, failed, cancelled and
tombstone items, so an undelivered brief could block the new epoch's
finished time and slot outcome. Processed items are not carried, so a
delivered revived-lane brief did not block it. The catch-up also said
"after the host restarted" in fixed wording, false after a manager
restart and false on a run that detected no restart.

Both acknowledgement consumers reconstructed the boot-only ID although
they held the epoch. An earlier epoch's processed notice therefore
passed team verify's `coordinator-ack` for the new epoch, and the team
driver timed its acknowledgement deadline from that notice and the
first readable same-boot report's finish time.

Two same-module defects rode along. A brief receipt's state was
discarded, so every known state reported `already-queued`: a failed or
cancelled brief counted its lane as briefed in the coordinator's
notice. Template validation trims any whitespace inside the braces,
but rendering replaced only the unspaced and one-space forms, so a
legal template with wider spacing was delivered half-rendered, and
sequential replacement could expand a placeholder an earlier value,
such as a slot reason, had introduced.

# Design

One key derivation, `RestoreEpoch::message_key`: the first eight
characters of the boot, plus, when the user manager is known, the
first twelve hex of the SHA-256 of the full boot and the manager,
NUL-separated, in the team driver incident hash's pattern. An unknown
manager keeps the legacy boot-only key exactly, short boots included,
so a manager-less host sees no identity change. A known manager
separates a restart in the same boot and a boot that merely shares the
first eight characters, and the manager identity itself never rides in
an ID. `RestoreEpoch` is passed into the briefs and the after-restore
messages, and the notice, bridge, catch-up, brief, verify and driver
all use the key. Supersede keys, queues, drains and report shapes are
unchanged, and the deliberately boot-only driver incident ID does not
move.

`RestoreEpoch::notice_message_id` is the consumers' one rule. A report
that provably belongs to this epoch and records a valid
`notice.message_id` wins, so a notice an earlier build queued under
the boot-only ID in this epoch is still the one judged. Another
epoch's report, a pre-epoch report under a known manager, and a
missing or invalid ID fall back to this epoch's own key.
Verify's notice age and the driver's deadline likewise read the finish
time only from a report of that epoch. The driver reads the report
before the notice, where it used to read it only for a pending
boot-only ID; a record whose epoch is unreadable, which its load
already refuses, sets no deadline.

The catch-up wording follows the report, as the coordinator's notice
does: user manager restarted, else host restarted, else the current
boot with no restart claimed, and the fresh-start sentence is
unchanged. A brief renders in one pass over the template, exactly as
validation reads it, so any legal spacing renders and a value is never
rescanned; an unknown or unclosed placeholder validation would have
refused stays as written for a hand-built configuration. A brief
receipt in transit, held or delivered is `already-queued`; failed or
cancelled refuses by name with the receipt's detail, so the existing
notice count makes the lane unbriefed; an unknown or unreadable
receipt leaves the queue itself to answer. Nothing is requeued under
a new ID in the same epoch.

The guide, `restore --help`, `team verify --help` and the suggested
brief text name the epoch; the restore drill derives the key
independently from the report's epoch instead of the boot alone. No
schema, flag, lock, directory, cadence, transport or harness support
grows, so no harness matrix cell moves. Restore is Rust-only, so the
Python edition moves only in version, guide and drill.

# Acceptance Criteria

- The epoch key is pinned by independently computed hashes: two
  managers in one boot, a boot sharing only the first eight
  characters, an unknown manager and a short boot keeping the legacy
  key, a matching report's recorded boot-only ID kept, and another
  epoch's, a pre-epoch, an empty, a null, a non-string, a path-shaped and a
  missing ID falling back.
- The existing manager-restart restore queues the new epoch's catch-up
  pending under its own ID, and the fixed notice, brief and catch-up
  expectations in the restore tests carry the known manager's key,
  while the manager-less supersede test keeps its boot-only IDs.
- In a real bridge queue, a pending earlier summary is superseded by
  the new epoch's text, the same epoch again queues nothing and keeps
  its text, and a delivered summary cannot answer for the next epoch.
- A pending brief is superseded by the new epoch's finished time with
  wider template spacing rendered, a same-epoch rerun is
  `already-queued` with the first text kept, and a fresh lane's
  catch-up names the user manager and the fresh start, never the host.
- A failed brief and a cancelled brief refuse with their reasons in
  the real queue, never `already-queued`.
- Verify's ack row, through the real queue state, passes the earlier
  epoch for itself, skips it for the current epoch with or without its
  report, and passes a boot-only filing only when the current epoch's
  own report records it.
- Catch-up wording covers manager, host and no restart; brief
  rendering covers tabs, newlines and wider spacing, a slot reason
  carrying two placeholders kept whole, and unknown or unclosed text
  as written.

# Notes

[spacecraft-preview] Filed and closed here as #3039
restore-epoch-message-ids, the number assigned at dispatch and free at
every local and remote branch tip when checked on `3d142c4c9`, the
local `origin/main` at dispatch, and rechecked before committing.
agentctl 0.3.24, the patch from this base, in every copy.

Residuals, named not hidden. The fresh-revive first prompt is
session-scoped, so its identity was never the defect, but its wording
still says the conversation could not be resumed after the host
restarted; threading the report's restart facts through the revive
path is a separate slice, and a configured brief template copied from
the old suggested text likewise keeps its owner's words. Verify's
queued-not-archived counts still read the first readable same-boot
report, so an earlier epoch's archived counts can fail a new epoch,
and watcher health is still judged by boot; neither was re-audited
here. The report file itself is still per boot and overwritten, and
the candidate order can in principle pick an earlier epoch's report
at the current location over this epoch's legacy one, losing a
recorded pre-upgrade ID and finish time, although restore writes the
current location. A pre-epoch report under a known manager is not
recognised for the notice even when the manager's start time could
prove the report, because the verify snapshot carries no such proof.
Manager identity is the epoch equality that already existed: a
manager becoming unreadable, or its identity source changing between
invocation and process, is a new epoch, and a known epoch followed by
an unknown one returns to the boot-only IDs an earlier manager-less
epoch may have used. Twelve hex is a 48-bit hash, as the incident ID
already accepts, and a non-ASCII boot prefix is refused by message ID
validation rather than queued. A failed brief proven to have reached
the pane still refuses and counts unbriefed, and no same-epoch brief,
notice, bridge summary or catch-up that failed or was cancelled is
sent again under a new ID. Headless and cloud queue-only refusals are
unchanged, verify still skips a missing notice, and a mixed fleet's
older verify cannot see a new epoch ID while its older restore still
writes boot-only IDs this build reads only through a matching report.

Verification is recorded in the commit body.
