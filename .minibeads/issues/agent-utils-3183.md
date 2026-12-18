---
title: 'validate-pin-set-hash: the pure hash over a tree'
status: open
priority: 2
issue_type: task
assignee: mu-shadow
labels:
- gate
created_at: 2026-12-18T09:03:37.719465+00:00
updated_at: 2026-12-18T09:03:37.719465+00:00
---

# Description

[galaxy mu-shadow] This builds only the hash from the #3149 design. The sampler, wrapper and provisioner need one answer from the bundle's tree, so the function takes tree bytes and the two Chromium revisions rather than reading a checkout or inventing browser evidence.

# Design

- Length-prefixed binary under a schema domain, with each pin contributing its name and a SHA-256 of its content.
- Both Cargo locks, both npm package shapes, Node's version and archive hashes, and both Chromium revisions. Toolchains, platform and the graph stay out.
- A missing file, ambiguous Node pin or malformed revision refuses instead of hashing a shorter list.

# Acceptance Criteria

- Deterministic fixtures prove every pin moves the hash, unrelated files don't, and refusal edges name the pin. No snapshot, provisioner, live job or credit.
