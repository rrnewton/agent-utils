---
title: 'farmd-pytest-sapling-image: the disposable farm cannot judge Python suites that need pytest and sl'
status: open
priority: 2
issue_type: feature
labels:
- farmd
- testing
created_at: 2026-12-19T05:09:13+00:00
updated_at: 2026-12-19T05:09:13+00:00
---

# Description

The pinned disposable farm image carries Python 3.12.3 but no pytest, no `sl`, and no git, and its build has no network step to install them from. Focused Rust slices route there happily; Python suites that need Sapling don't. #3187 wrkslots-eden-remove-aggregate-timeout found this first, because `py/wrkslots/tests/test_eden_salvage.py` skips entirely when `sl` is absent. Adding a pytest runner alone would manufacture skips rather than evidence, so slice 1's Python proof stayed on the lane's own scratch fixtures and strict mypy.

This issue tracks the image, and it doesn't block #3187. Later slices keep their local scratch evidence until an image exists, and nobody should read a green farm leg here as Python coverage in the meantime.

## What the image needs

A pinned layer over the current vendored Cargo image, built from named packages rather than copied host binaries:

- pytest at a pinned version, with its dependencies resolved offline at build time
- Sapling (`sl`) at a pinned version, since the Eden suites judge real repository behaviour through it even though every fixture is scratch and the daemon is a stub
- git, because several suites and checkout steps assume it
- a fixed pytest runner beside `cargo-focused`, taking test paths and filters from the profile's argv and never from the bundle

The runner has to refuse a run whose collected count is zero, and it should print passed, failed, and skipped counts into the result file. A suite that skips because a binary is missing must read as unevaluated, exactly as the ClassAd cases do without their image.

## Acceptance

- The image builds offline from named, pinned inputs, and its digest and package versions land in the terms beside the Cargo image.
- One disposable job runs a scratch Eden salvage subset for real, with counts in the result and no skips.
- A deliberately absent binary makes the runner refuse by name rather than report green.
- Standing farm profiles, vetoes, and tokens stay untouched; this is disposable-farm equipment until an operator says otherwise.

Building it needs an operator decision about where pytest wheels and a Sapling package may come from, because the farm hosts have no general network route for image builds. That decision is the first step, not an implementation detail.
