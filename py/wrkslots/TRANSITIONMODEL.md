# wrkslots formal models (TLA+)

The registry's persistent state, locks and crashes are modelled
in TLA+ under `py/wrkslots/spec/` and checked with TLC. The
Python explicit-state explorers that used to live here
(`transitionmodel.py`, `lifecyclemodel.py`, #1568/#1828) were
deleted in #2090 (owner direction: one model, in TLA+); their
findings (#1807, #1766, C1/#1830, C2/#1831, contention) are
preserved as TLC configurations below and in
`ai_docs/reports/research/2026-11-18-wrkslots-model-check.md`.

## Specs

| Spec | Models |
|---|---|
| `spec/WrkslotsTransition.tla` | Two slots, concurrent actors with program counters, the revision chain, ACTIVE snapshot, per-slot journals (inline/sidecar/expanded forms), the mutation lock, seals, crashes (#1828/#2043) |
| `spec/WrkslotsLifecycle.tla` | One slot's lifecycle: row, storage, owner proof, handoff, hold, journal, validate publication (#1568) |
| `spec/WrkslotsLock.tla` | Lock acquire/hold/release for a repeating recover-absent hog vs heartbeat/create under a non-FIFO flock (#2090) |

## Check it

Gated: `py/wrkslots/tests/test_tlc_gate.py` runs the small
config set in validation when a checksum-pinned jar is
provisioned (`TLA2TOOLS_JAR`, else
`~/.local/share/tla2tools/1.7.4/tla2tools.jar`, sha256
verified); without a jar it skips by name and the gate has no
model-check coverage on that host. Manual, opt-in (never run
by validation, never downloads):

```bash
TLA2TOOLS_JAR=~/.local/share/tla2tools/1.7.4/tla2tools.jar \
  py/wrkslots/spec/run_tlc.sh
```

## Recorded verdicts (TLC 2.19)

Transition (states = distinct): `current` passes (133,044);
`fork` fails with the #1807 interleaving (RmLoadFree →
RmSalvage → HbAppend → RmCaptureIdentity → RmAssert →
RmAppendBasis); `pre1766` fails deleted-while-locked (765);
`allfix` passes (126,660); `shapes`/`shapes2` fail with the
C1 wedge shapes; `sidecar` fails ReloadEqualsMemory at the
fence step and `sidecar-form` fails with the completion
refused and journal left (the #2041 class), both closing
under `NormalizeCompare` (`sidecar-fixed` passes);
`contention` reaches the busy witness while
`contention-safety` passes; `liveness` fails on current main
(C1) and `liveness-fixed` passes; the global-journal window
configs confirm a disjoint create/adopt refuses busy beside
a live finish journal and never commits in the window.
Lifecycle baseline: Safety holds, Liveness fails (no
finisher), 11,795 states. Lock: pre-#2088 starves (temporal
counterexample, 48 states), post-#2088 passes (30 states).

Bounds mirror the deleted explorers': two slots, heartbeat
versions ≤ 2, adopt 5 rounds, one expiry tick; action names
are the old Python model's, so counterexamples read the same.

## Eden deferral isn't covered (#3187)

Eden removal now enters a deferred finish of the same shape
the transition spec describes for Git, but the spec doesn't
cover it, and a green `test_tlc_gate.py` run shouldn't be
read as if it did. That test also skips by name without a
pinned jar, so on most hosts it proves nothing either way.

The gap isn't subtle. The comment above the removal actor
promises PCs 11-13, yet the actions run
`RmReleaseForDelete` into PC 11, `RmDeleteOutOfLock` into
PC 12, and `RmCompleteDeferred` straight to DONE, so
there's no PC 13. There's no deletion flock either;
`jlive` stands in for a journal whose remover is still
alive. Eden then breaks three assumptions the window rests
on. `RmDeleteOutOfLock` is atomic and changes only
`storage` and `delDone`, leaving `jrnl` unchanged, while
an Eden deferral writes the `removing` journal inside the
unlocked phase. Storage is fenced before Git's window
opens, where Eden has no fence, so its checkout stays live
and the fresh enumeration can refuse -- and the model has
no refusal exit from the window, only `CrashOf`, which
clears `jlive`. Finally `RecFinishArchive` always
completes once the journal isn't live and the owner is
proven dead, while Eden recovery can refuse on a changed
checkout, a spent budget or a ledger needing judgement,
so `OneRecoverCompletes` doesn't hold for Eden and the
liveness configurations would be claiming something false.

What transfers is narrower, and it's what the implementation
was held to: the journal is live before the locks go, a
concurrent recover reports busy rather than finishing the
same slot, and completion appends against the current tip
after reloading. Those shared facts are a reason to expect
`NoViol`, `LoadableOrGhosted` and the window invariants
to hold for Eden as they do for Git, since none of them
knows what a checkout is, but nothing has proved the
transfer: the model hasn't run an Eden window, and the
three broken assumptions above are exactly where an
expectation like that can fail quietly. Real coverage
would be a model change of its own -- a journal write inside the window, a refusal
exit that keeps the journal, and recovery that may refuse
-- and it hasn't been made.

## Seeded fuzz

`tests/lifecycle_fuzz.py` generates seeded random command
sequences over two slots in a scratch registry — create,
adopt, heartbeat, hold/unhold, finish (with its fence seam
interrupted), transfer-owner, remove, recover — injects
crashes at the CLI test seams, decodes the real state after
every step, and judges it against the invariants above; a
concurrent mode runs two worker processes on disjoint slots.
`tests/test_lifecycle_fuzz.py` gates a fast subset; the long
soak is opt-in by hand. `tests/test_fault_fsync.py` pins the
directory-fsync-after-rename family.
