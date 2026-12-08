---
title: 'agent-utils-land-main-default-engine-herdr-run: make land-main internal herdr-run fetch and push work on the default engine'
status: open
priority: 2
issue_type: task
created_at: 2026-12-08T12:55:00+00:00
updated_at: 2026-12-08T12:55:00+00:00
---

# Description

Reported 2026-12-07. land-main's internal herdr-run fetch and push fails with exit code 3 (`git fetch github main failed`) on one host unless `DAGRUN_ENGINE=python` is set.

That environment setting is the current workaround. The land-main script itself is not in this tree at filing time, so the first step is to locate its tracked home or the herdr-run call it makes; the defect may be in that call, not in herdr-run. Make land-main work on the default (Rust) engine instead, so no workaround is needed.

# Acceptance Criteria

- land-main's internal herdr-run fetch and push work on the default engine, without `DAGRUN_ENGINE=python`.
- A test drives `land-main --dry-run` through the default herdr-run.
