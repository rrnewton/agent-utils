---
title: 'farmd-portal-suite-validation: run the portal suite in validation, with its packages declared'
status: open
priority: 2
issue_type: task
labels:
- farmd
created_at: 2026-12-16T22:12:28.476031723+00:00
updated_at: 2026-12-16T22:12:28.476031723+00:00
---

# Description

[galaxy mu-portaltypes] Nothing runs `rs/farmd/portal/test_portal.py`. The suite covers the portal's fail-closed authentication, SSH key injection controls, end-to-end registration and both installers, and it passes 31 tests when someone runs it by hand, but no validation step names it. That's how the portal reached main with 17 strict-typing errors and a suite that couldn't even collect in the gate's Python.

The selector half is already fixed, so a Python change under `rs/` now runs repository-wide typing beside its crate gate. Typing isn't the suite, though. Three separate things keep the tests themselves out:

- `validation/components.json` gives farmd an empty `test_files`, and no DAG node mentions the portal.
- `scripts/run_component_tests.py` discovers tests only under `py/` and refuses a component test file that doesn't live there, so the suite can't be registered where it sits without either moving it or teaching the runner about test files beside a Rust tool.
- No manifest declares PyJWT or cryptography. Neither CI install line names them (`.github/workflows/cross-dagrun.yml` and `.github/workflows/nightly-all.yml`, which must stay character-identical), the gate Python hasn't got PyJWT, and the deploy unit simply runs `/usr/bin/python3` and assumes the host has both. The code loads each package by name behind typed protocols now, so type-checking needs neither, but running the suite needs both for real.

Provisioning real PyJWT into the validation and CI environments is the decision this issue owns. It's worth making on purpose rather than widening every CI lane for one file by reflex: a dedicated step in an environment that declares its packages may well beat adding both names to the shared install line. Whoever takes it should also decide whether the suite moves under `py/` or the component runner learns to find tests elsewhere, since that choice outlives the portal.

# Acceptance Criteria

- [ ] A validation step runs the portal suite, and a portal-only change selects it.
- [ ] PyJWT and cryptography are declared wherever that step runs, CI included, with the two workflow install lines still in step if they carry them.
- [ ] The suite's home is settled: it moves under `py/`, or the component runner accepts tests beside a Rust tool.
- [ ] A deliberately broken authentication guard turns the step red, so the wiring proves it can fail.
