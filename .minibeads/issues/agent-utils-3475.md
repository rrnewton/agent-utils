---
title: 'farmd-client-names: farmd fixtures describe workloads, and the checker catches registry suffixes'
status: open
priority: 0
issue_type: bug
assignee: mu-shadow
labels:
- farmd
created_at: 2026-12-28T05:26:34+00:00
updated_at: 2026-12-28T05:26:34+00:00
---

# Description

[galaxy-preview mu-shadow] `repository.hygiene.client-names` fails on fresh main `9c1cf1e9bd67`, so every gate over that main goes red on a step its own change didn't touch. The checker names seven lines under `rs/farmd/src/` — image prefixes and fixtures in `shared.rs` and `worker.rs`, and an assertion in each of `cas_resolver.rs` and `dag.rs` — which name a project that consumes this repository. #86 scrub-client-names already settled the rule: describe the behaviour, or use a neutral label a reader can resolve.

Seven lines isn't the whole residue, and scrubbing only those would leave the name published. A raw substring survey of the tree finds seven more lines in `htcondor.rs`, `scheduler.rs`, `server.rs` and `worker.rs`, where a registry organisation spells the name with a lowercase suffix glued on. The checker's trailing guard refuses a lowercase continuation because an ordinary English word needs that room, but the coined name doesn't, so the shared guard waved the registry form through. The fix therefore has two halves: neutral workload and registry labels everywhere the name stood, and a pattern that gives the English guard to the English word alone.

Nothing here rewrites history. The commits that carried these lines stay as they are, and this change doesn't claim otherwise; it cleans the tree a reader checks out and closes the hole that let half of it stay invisible. The two assertions don't get a neutral name swapped in, either, because an exact opaque key beside each one already proves more than naming what a key lacks, and the on-disk path now gets that exact treatment too.

# Acceptance Criteria

- No tracked file outside the checker's exemptions carries either consuming project's name as a raw substring, and `scripts/check_client_names.py` passes over the tree and the landing messages, where it failed with seven lines on the base.
- The checker catches a coined name with a lowercase or digit suffix and still passes ordinary English, with self-test controls for each, and the old pattern is shown missing the registry form the new one catches.
- The image fixtures keep their meaning: each allowed prefix still matches the image it admits and still refuses the untrusted one, proved by running the six farmd tests the edited lines sit in.
- mu-condor reviews the change cold before one admitted gate, which runs only after the coordinator grants it.
- The Windows smoke types cleanly where `WinDLL` doesn't exist: its first gate found that main already carried a direct `ctypes.WinDLL` call the Linux checker can't see, so the successor names it dynamically the way the same file's `user32_dll` helper already does. Nothing about what the smoke proves on Windows changes.
