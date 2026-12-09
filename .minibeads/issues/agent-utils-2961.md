---
title: 'ws-machine-triage-cleanup: disk and config hygiene across the hosts'
status: open
priority: 2
issue_type: epic
labels:
- workstream
created_at: 2026-12-09T01:13:16+00:00
updated_at: 2026-12-09T02:20:07+00:00
---

# Description

Interim workstream record seeded per #2954 workstream-registry. The tracker tool does not accept the workstream type yet, so this record is an epic with a workstream label and the checker keys on label or type. The field block below is the machine-readable record; keep it current as the workstream moves.

```yaml
id: ws-machine-triage-cleanup
title: 'ws-machine-triage-cleanup: disk and config hygiene across the hosts'
goal: 'Disk and config hygiene on the primary host, the secondary hosts, and the remote leaf host.'
origin: '(not traced)'
priority_source: owner
state: active
coordinator: coordinator
hosts: [primary host, secondary host, remote leaf host]
lanes: [coordinator, orc030, orc176]
last_progress: '2026-12-09: completeness was answered in the fold receipt; secondary-host phase-1 cleanup is settled with 188 GB of free-space recovery, and sync conflicts were deleted on the owner word.'
next_step: 'Temporary-file triage phase 2 and log retention, per the owner picks.'
stop_condition: 'Free-space floors hold for 7 days.'
resume_trigger: ''
closure: ''
mirror: single-tracker
notes: 'Interim workstream record seeded per #2954 workstream-registry; epic with a workstream label until the tracker accepts the workstream type.'
```

# Notes

Interim workstream record seeded per #2954 workstream-registry; epic with a workstream label until the tracker accepts the workstream type.
