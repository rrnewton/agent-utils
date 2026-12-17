---
title: 'validate-pin-set-design: what a tree asks for, hashed'
status: open
priority: 2
issue_type: task
assignee: mu-shadow
labels:
- gate
created_at: 2026-12-17T01:56:53.281902041+00:00
updated_at: 2026-12-17T01:56:53.281902041+00:00
---

# Description

[galaxy mu-shadow] Design only, in ai_docs/plans/2026-12-16-validate-pin-set.md. A worker with no network can only run a tree whose dependencies it already holds, and the pin set is how it knows before a lease moves. The translator leaves pin_set_sha256 null today rather than inventing one from a checkout that has since moved.

# Design

- The sampler, wrapper, and provisioner all compute it from the bundle tree, and they have to agree. A hint nobody verifies is a claim.
- Length-prefixed binary under a schema domain, following farmd manifests. Each pin contributes a name and a content hash; version strings do not appear, and a missing file refuses rather than shortening the list.
- Toolchains belong to the image, since there is no rust-toolchain file and rust-version is a floor. Platform comes from the profile, and the graph stays in the structured plan.
- Snapshots accumulate by pin set and the coordinator grants each eviction, because the queue and cohort record do not live on the worker. A miss is not a red and spends no attempt.

# Acceptance Criteria

- A reviewer can staff the pin-set computation without re-arguing its contents.
- No code, snapshot, provisioner, or live job.
