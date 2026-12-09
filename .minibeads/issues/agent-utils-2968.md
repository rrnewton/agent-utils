---
title: 'retire-absent-row-auth: remove --retire-absent-row deletes a row without caller ancestry proof or census'
status: open
priority: 2
issue_type: task
assignee: wrkbox
created_at: 2026-12-09T05:23:30.659853782+00:00
updated_at: 2026-12-09T05:23:30.659853782+00:00
---

# Description

Found while answering the F.2 absent-row question (S13 train, 2026-12-09). _retire_absent_row (#2083) deletes an absent-directory slot row when the caller names the recorded agent and generation and the recorded owner is live. It captures no caller process: --coordinator-pid is parser-required but unused on this path, and no ancestry proof ties the caller to the owner or coordinator. Any same-UID process that knows slot+agent+generation (all readable from status) can retire another lane's absent row while its owner lives, and the path runs no process census, no storage proof beyond slot-dir absence + no per-slot image record, and no bind/Eden state cleanup. Fix direction: require the owner proof remove now accepts (--owner-pid in invoking ancestry, equal to the recorded owner) or coordinator ancestry, matching every other destructive verb; keep the no-salvage fast path only under that proof. Validate rows already refuse this mode; agent rows are the exposed surface.
