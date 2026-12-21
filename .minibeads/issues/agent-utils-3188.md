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

## Progress, 2026-12-20

The image, the runner, and the dark profile terms are in
`rs/farmd/images/pytest-sapling/`, and the premise above needs one
correction: the current Cargo image already carries git 2.43.0, so
the recipe asserts it and fetches none. Pytest 9.2.0 with its whole
closure and Sapling 0.2.20261103-145137+6282ac56 are pinned by their
publishers' hashes, the build fetches, pulls, and networks nothing,
and the baked digest and package versions are in the terms.

Two conditions came with it, both declared in the terms. Public
Sapling makes `.hg` repositories only in its test mode, so the runner
sets `TESTTMP` and `SL_REPO_IDENTITY=hg` and names both on every
result. The container also needs a machine identity, so farmd gained
an opt-in `"host_machine_id": true` that binds the host file
read-only for named trusted submitters at network none, rather than
baking a synthetic id every worker would share.

A disposable farmd job ran the whole Eden salvage suite for real:
33 collected, 31 passed, 2 failed, none skipped. Both failures are
`unknown command 'hide'`, because public Sapling hasn't got that
command and no release extension provides it. The dark profile
deselects those two by name, and that job succeeded with
`junit_tests=31` and 2 deselected in the counts. A masked Sapling
tree makes the runner refuse by name at 78, and a missing identity
bind refuses at 82. Standing profiles, vetoes, and tokens stayed
untouched, and making the fixtures dotdir-agnostic, or giving them a
hidden-draft seam public Sapling can serve, remains suite work rather
than image work.

A cold review then caught the runner manufacturing small dishonesties
of its own, and the follow-up closes them: JUnit's total keeps its
own `junit_tests` name instead of posing as collection, deselection
comes only from pytest's first collection line, corrupt or
self-contradicting JUnit refuses by name with the result written, a
broken-but-present binary and a malformed identity refuse too, and
doctor and the terms claim only the boundaries the code holds, since
artifacts and a checkout's conftest stay trusted-code surfaces. The
fixes changed the runner, the install step, and the Containerfile
after the judged bake, so that digest doesn't contain them: a rebake
from the same pinned inputs, a new recorded digest, and a rerun of
the disposable job are what's left before the fixed image judges
anything.
