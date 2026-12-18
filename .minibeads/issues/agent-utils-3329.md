---
title: 'missing-image-retire: retire a slot whose image file is gone'
status: open
priority: 1
issue_type: feature
assignee: storage030
created_at: 2026-12-18T20:30:00+00:00
updated_at: 2026-12-18T20:30:00+00:00
---

# Description

[galaxy-preview storage030] Wrkslots refuses to remove a slot whose image file
no longer exists, because the image isn't mounted, and the remedy it names is
`wrkslots image mount`. That remedy can't work on a missing file, so the record
can't be retired through any supported route and the registry stays inconsistent.

Let a coordinator retire a slot whose image file is provably missing. The receipt
should name the missing image, the branch and tip from the common repository, the
handoff, and the unknown uncommitted state. Refuse when the image exists but
merely isn't mounted, since mounting is the right remedy there.

Acceptance: a released slot with a deleted image retires cleanly with that
receipt, and an unmounted-but-present image still refuses.
