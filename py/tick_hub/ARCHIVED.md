# tick_hub (Python edition) — ARCHIVED

This Python edition of tick-hub is not kept at parity with the Rust edition.
It was archived on 2026-11-22 at
commit bed289eb7c84984bbe878efaa17b1d36ea56fdd5, when it was equivalent to the Rust edition at commit
bed289eb7c84984bbe878efaa17b1d36ea56fdd5 (tick-hub 0.2.0). Annotated tag:
`archive/py-tick-hub-2026-11-22`. Tracking issue:
#2139 python-editions-archive-and-parity-retirement.

The live tool is the Rust edition (`rs/tick-hub/`; `cargo install tick-hub`).
Config and ops-state files written for this edition remain readable by the
Rust edition; no persisted format changed at archival.

The engine resolver refuses the Python edition, while invoking
`py/bin/tick-hub` directly still executes it. Direct consumers still use
that path, and both editions have been edited for the same behaviour since
archival. The complete Python test suite therefore runs in
`python.tick-hub.test`, selected through the tick-hub component in
`validation/components.json` (#2943 tick-hub-python-suite-in-dag). That gate
covers the edited Python surface. It does not revive a parity differential
or make the resolver accept this edition.

Known divergence: this edition's `tick --dry-run` flag has no Rust
counterpart (the Rust default already persists nothing without `--flush`).

To revive this edition: restore the
`cross.tick-hub.differential` job in `validation/cross.dag.yaml` and the
tick-hub entries listed in the archival commit, and bring the edition back
to differential parity before changing `validation/editions.json`.
