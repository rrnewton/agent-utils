---
title: 'launcher-cargo-fallback-refusal: Rust launcher finds cargo after PATH stripping and runs it with an empty rustc (rc 3) instead of a named 127'
status: closed
priority: 2
issue_type: bug
labels:
- launcher
- rust
created_at: 2026-12-08T22:41:51Z
updated_at: 2026-12-08T22:41:51Z
---

# Description

A parity run of `test_engine_resolver_source_pin` failed twice in its
without-rustc cases. After PATH stripping, the Rust launcher
(`rs/bin/cargo-runner`) still found cargo and ran it with an empty rustc,
exiting rc 3, instead of the named 127 refusal the slow path owes when its
compiler is absent or unusable. Host details are redacted; no host names are
recorded here.

Cargo present never substitutes for rustc. Empty toolchain environment
values (for example `RUSTC=` from a test or caller) must not reach cargo,
and bare command names must be resolved from the caller's PATH entries
explicitly, never from a shell hash, a shell default PATH, or the current
directory. A broken rustc whose `rustc -vV` fails or reports no usable host
target is the same named 127, not rc 3, and cargo is not invoked first.

A verified snapshot execs without a compiler (the earlier without-rustc
work), and an unusable compiler with no build-affecting overrides should not
block that verified snapshot either. Ensure-only, no-build, and probe
semantics stay as they are.

# Acceptance Criteria

- Cargo present (logging shim) with rustc absent after PATH stripping: the
  slow build and ensure-only refuse 127 naming the Rust compiler, and the
  cargo log is absent.
- A broken rustc shim (`-vV` fails, or reports no usable host target)
  refuses 127, not 3, before cargo is invoked.
- Empty toolchain environment values do not reach cargo; cargo receives the
  resolved absolute `RUSTC`.
- A verified snapshot still runs and probes without rustc, and with a broken
  rustc when no build-affecting override is set; an override with a broken
  rustc refuses 127 before cargo.
- Probe (75 cold), no-build (127), and ensure-only semantics are unchanged.

Verified on main: code landed in 99695c75d; resolver source-pin tests 30 pass.
