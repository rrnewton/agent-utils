---
title: 'farmd-client-core: shared types before a client crate'
status: open
priority: 2
issue_type: chore
labels:
- farmd
created_at: 2026-12-16T17:00:00Z
updated_at: 2026-12-16T17:00:00Z
---

# Description

Dashboard and health imported the worker and doctor only for structs.
`Profile`, `WorkerConfig` and the storage snapshot types now live in
`shared`, with worker re-exporting its config so call sites don't move.
No client crate and no Windows stub yet; that waits for the owner's
route call and a CI job that can build it.
