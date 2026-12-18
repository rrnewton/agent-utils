---
title: 'replace-dry-run-journal: a dry run plans a fresh session instead of the interrupted replace it would resume'
status: open
priority: 1
issue_type: bug
labels:
- agentctl
created_at: 2026-12-18T08:37:49.611030619+00:00
updated_at: 2026-12-18T08:37:49.611030619+00:00
---

# Description

[galaxy_preview_int] A replace whose brief demonstrably landed can still leave an interrupted journal, and the dry run that's supposed to tell an operator what finishing it would do instead plans a brand-new replace. In the live case on 2026-12-18, the receipt showed the brief delivered and the lane had answered twice, yet a later replace with a different purpose exited 75 with "an interrupted replace recorded a different purpose_option; rerun it as it started". Dry-running the first replace exactly as it started, `--brief-inspected` included, planned another fresh session carrying the old brief, so the operator quite reasonably didn't run it.

## What the code actually does

The real rerun is safer than its dry run suggests, at least at the phase this lane almost certainly sits in. `fresh_in_place` in `rs/agentctl/src/subagents/revive.rs` reads the standing journal first, refuses any choice that differs from it, and resumes from the journal's phase. Once the revive has happened, the journal moves under the new token at phase `handoff`; a rerun there revives nothing, queues nothing, and only finishes the owed work, which is the slot rebind, the clearing of the old progress metric and landing hold, session capture, any owed rename, and former-token severing. `--brief-inspected` suppresses the brief-owed note when `brief_owed` is what kept the journal standing, and an empty notes list is what deletes the journal. So the supported settlement already exists. It just can't be seen from outside.

`replace_plan`, which `--dry-run` calls, never looks for a journal at all. It loads the live record, proves a pane, and describes a fresh session from the caller's options, so it answers a question nobody asked and contradicts the operation the real command would resume. That's the defect, and it matters more than a cosmetic plan would: the dry run is the one safe check an operator has before touching a lane that's working, and here it talked them out of the right command.

## What's owed

The dry run should read the journal the way `fresh_in_place` does and plan the resume: the phase, what the journal says is still owed, whether anything would be revived or queued, and the same refusals for choices that differ from the recorded ones. At `handoff` it should say plainly that no session is created and no brief is typed again. A dedicated settle or abandon command may still be worth having for a journal whose lane no longer needs the owed work, but it isn't needed to close this case, and adding one before the dry run tells the truth would give operators two ways to finish an operation and no way to see which one applies.

Evidence still to collect from the reporting coordinator: the exact first and second command lines, the agentctl version and commit, and the journal's phase, `brief_owed`, and message id, with the brief text itself left out.

# Acceptance Criteria

- [ ] replace --dry-run with a standing journal plans the resume, naming the phase and the owed work, and says when no session will be created and no brief typed.
- [ ] Choices that differ from the journal refuse in the dry run exactly as they do in the real command.
- [ ] A handoff-phase journal whose brief was delivered has a test that fails before the fix.
