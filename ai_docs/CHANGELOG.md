# ai_docs changelog

Dated design and report documents added to `ai_docs/`, newest first.

No `CHANGELOG-PROTOCOL.md` exists in this repository, and the root
`CHANGELOG.md` covers user-visible changes. This file therefore uses one plain
rule: one line per dated document, with its date and path. Replace this rule if a
protocol is adopted.

## 2026-12-20

- [Runner self-upgrade: survey and dark core](plans/2026-12-20-runner-self-upgrade.md) — every farm, agentctl, chat-server, Python, timer and unrecognized runner judged for drain, handoff, restart, between-runs swap or refusal, plus the signed-manifest transaction the new dark `runner-upgrade` library implements: verify before any execution, immutable version directories, a floor that survives rollback, health before the old version goes, and the operator decisions (release key first) that block wiring it up (#3102 runner-self-upgrade).

## 2026-12-19

- [A TTL driver that heartbeats living lanes](plans/2026-12-19-wrkslots-ttl-driver.md) — observed renewal on exact-process and registry proof, a watch duty beside the lane lifecycle, and a staged report timer that never removes anything; preserved commits still come first (#3134). Design only, no timer installed.

## 2026-12-18

- [Governed placement in a disposable HTCondor pool](reports/measurements/2026-12-18-htcondor-placement/REPORT.md) — twelve cases on a busy shared box, from consent and a full foreground band through drift reclaim and freeze beside veto, plus the isolation rerun's negative legs, with the sanitized rerun driver and the limits the run doesn't cross.

## 2026-12-16

- [HTCondor mixed shapes](reports/measurements/2026-12-16-htcondor-mixed-shapes/REPORT.md) — one disposable two-host pool, 15 farmd jobs against artificial partitionable caps, a shared port in the ephemeral range hiding a node for 117s, and the scripts and sanitized logs; scratch binary, so no claim about current farmd, Rank, or packing quality (#3008 job-farm-prototype).
- [Sampler preparation: selection, drops, and adjudication](plans/2026-12-16-validate-sampler-prep.md) — one record per distinct head, deterministic narrow-green selection, drops by reason class, and adjudication by rule; the empty-failure definition needs settling first. Design only.
- [Per-step memory in the dagrun journal](plans/2026-12-16-dagrun-journal-memory.md) — peaks, applied caps, learned-cap flags, and memory.events move from the profile row into step_end in both editions. Design only.
- [The pin set: what a tree asks for, hashed](plans/2026-12-16-validate-pin-set.md) — dependency pins hashed by content from the bundle tree, immutable snapshots keyed by pin set, coordinator-granted eviction, and a miss that is not a red. Design only.
- [The local spool and the typed validate request](plans/2026-12-16-validate-spool-typed-request.md) — gate.py spools what it ran on its own host, a translator turns that into enumerated fields or refuses by name, and farmd accepts a validate request it validates three times; profile fingerprint, image and snapshot identity, and worker facts stay the worker's to advertise. Design only, no live submission and no credit.
- [A generated farmd HTCondor pool, run once on loopback](reports/measurements/2026-12-16-htcondor-generated-pool/REPORT.md) — the disposable proof behind #3139, with its driver, cases, teardown, and the three template defects it caught.

## 2026-12-08

- [Agent-history record: paged history for a tailing liaison](plans/2026-12-08-agent-history-record.md) — rundown of the current bridge, trace, queue, chat-copy, and transcript records; audit of an optional sealed-page history with absolute cursors; keep-up options and a test plan with measurable bars. Design only, no implementation.
