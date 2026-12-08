---
title: 'agent-utils-team-contained-writes: contain all wrkslots and agent writes to designated work trees with managed registries and a nightly leak report'
status: open
priority: 1
issue_type: task
created_at: 2026-12-08T12:55:00+00:00
updated_at: 2026-12-08T12:55:00+00:00
---

# Description

Owner request, 2026-12-07. Follow-on of #2889 agentctl-lanes-in-wrkslots-box-by-default.

All wrkslots and agent writes should be contained to the designated work trees (this repository's work trees and a consuming work tree), with managed per-team registries for the write locations that today accumulate outside them:

- home cache directories (about 97 GB in total on one host, across several large tool caches);
- container images (about 14 GB);
- harness transcripts (about 151 GB);
- toolchain caches (about 13 GB across the compiler and package caches);
- temporary files;
- agent scratch space (about 34 GB).

Plus a nightly leak report naming writes that escaped the designated work trees and registries.

No deletes during the drain: while existing work drains, this work must not delete the accumulated caches, transcripts, scratch, or other data it inventories.

# Acceptance Criteria

- A test covers the named behaviour: agent writes are contained to the designated work trees and the managed per-team registries for caches, container images, transcripts, toolchain caches, temporary files, and agent scratch.
- The nightly leak report names writes outside the designated work trees and registries; a test covers the named behaviour.
- No deletes happen during the drain.
