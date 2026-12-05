---
title: 'wrkslots-global-lock-writer-starvation: back-to-back readers starve writers on ACTIVE.global.lock, and a queued create holds config.lock for its whole wait'
status: open
priority: 1
issue_type: bug
labels:
- wrkslots
- locking
created_at: 2026-12-05T17:28:05+00:00
updated_at: 2026-12-05T17:28:05+00:00
---

# Description

On 2026-12-05, about 200 lanes ran one `wrkslots write-handoff` each, on top of their status reads and adopt retries. The short calls held `worktrees/ACTIVE.global.lock` as readers back to back with no gap, and writers starved:

- A `wrkslots create` waited its full 900 s as a queued writer and was refused with "state lock is busy". Nothing was created.
- Write-handoff calls were refused again and again ("state lock is busy", "configuration lock is busy"); one lane was refused seven times.
- The queued create held `config.lock` for the whole 15 minutes, and another slot's heartbeat hung for about five minutes in the same window. Whether the pair hold alone caused the heartbeat hang is unproven: a default heartbeat waits at most min(10 s, TTL/3) plus one equal fallback wait, so a five-minute hang needs an explicit long `--wait-lock` or time outside lock waits. Write-handoff and release already release the config pair before queueing, so their configuration-busy refusals came from the create holding it.

The turnstile that should prevent reader starvation exists but leaks twice. A reader defers to a waiting writer for at most 10 seconds and then takes the registry lock anyway (`_REGISTRY_INTENT_DEFER_SECONDS`, `py/wrkslots/cli.py:7737`); that escape starves a writer only when readers already inside hold the lock longer than 10 s, which measured holds of about 33 s at consumer scale satisfy, though the hold durations in this window are unverified. And a reader releases the turnstile before its global flock (`py/wrkslots/cli.py:7890`), so passage and acquisition are not atomic. The load was mostly writers, and `flock` gives exclusive waiters no FIFO order, so writer-herd contention is a likely co-cause; writer ordering is #2835, not this issue. This issue gives reader-vs-writer fairness only.

Separately, create and the other keeper mutations hold the config pair across the whole queue for the registry locks (`py/wrkslots/cli.py:53211`), so one queued writer blocks every other command's configuration check for its full wait.

# Design

Approved design (the liaison, 2026-12-05; cold-reviewed). Full note: the lane design record for this issue.

Fair admission on the existing turnstile file `ACTIVE.global.intent.lock`, with no new files and no new persisted fields:

- The 10 s reader escape timer is deleted in both editions. A reader holds admission shared across its global acquisition and releases it right after the global lock is held, as writers already do, so passage plus acquisition is atomic against a writer's announcement.
- The escape's one documented purpose — a reader waiting on a child reader — is kept narrowly: while a process holds the global lock shared, wrkslots' spawn helpers pass a re-entrancy token only in the `env=` of subprocesses spawned during the hold, never in `os.environ`, and every wrkslots process strips it after reading, so it lives one generation. A child accepts it only when `os.getppid()` equals the token's pid both before and after `pidfd_open` on that pid (a reparented child fails, closing pid reuse and leaked or forged tokens), the lock device/inode matches, and a non-blocking shared probe on a fresh descriptor is granted. The probe and device/inode are filters, not proof. Re-entrancy covers direct children only; the stated residual is a direct child started during the hold that reads after the holder released while the holder lives, barging once per such child, bounded by the intent cap.
- A writer may hold admission exclusive only up to 240 s while waiting for the global lock, strictly below the 300 s reader floor with a 60 s margin. At the cap it drops admission and refuses by name with the slot unchanged; dropping admission wakes queued readers in the kernel. The cap binds only the drain phase, starting at the intent grant. Fenced finishes are capped too: a capped fenced finish refuses by name keeping its journal and seal, and its refusal names `wrkslots recover` as the next step.
- Top-level readers (status, doctor, audit, unpushed) get a generous bound: an explicit `--wait-lock` is unchanged, otherwise 300 s instead of 30 s, so routine reads do not fail under normal load. The overlap re-read inside lock-free validation takes the same 300 s floor, because its purpose is waiting for a mid-retirement writer to finish; its fallback of reporting the first overlap finding is unchanged. Retirement-candidate reads keep their caller bounds.

No config pair held while queueing:

- Every keeper and fenced finish flips to release mode: the configuration check runs under the pair, the pair is released, and only then does the command queue for admission, global and machine locks. Keep mode is deleted once unused.
- The check reloads the configuration bind-free from one read of the file's bytes, parses and hashes those same bytes, and records the SHA-256. Under global+machine, before the body runs, the file's SHA-256 must still match; on mismatch the command refuses by name that the configuration changed while queueing, with nothing written. That gate replaces the held pair's guarantee for create's stamped layout, TTL, identity and sharing values.
- One window is accepted and stated: a configuration writer can replace the file during a mutation body, after the gate. The body still commits judged from the gated configuration object, records keep their per-record TTL, and the writer's registry phase then queues behind the body and validates under its new file. Every registry write still serializes on the global exclusive lock, which every supported older writer also takes.
- Configuration writers (init, config-convert) take the pair alone, write, release it, then take the normal mutation path. The adopted-delegation shape is unchanged; the one named exception to the no-hold rule is a delegated `config.lock` held by the coordinator while wrkslots waits on the root flock inside the brief check.

Bounded, named waits:

- Every wait on the five registry/configuration locks is bounded by the single mutation or reader deadline. Refusals are text-only and name the lock, its path, the seconds waited, and the holder class from non-blocking probes on a fresh descriptor (another writer waiting, shared holders, an exclusive holder), or "holder unknown". No `/proc` reading of other processes in any form, no journal or pid listing, no lock-file payloads, and no JSON shape change: the lock-busy object's keys stay exactly as they are and the message keeps the "lock is busy" substring consumers match.
- A scoped validation finish probes the finish deletion flock before its journal write and refuses by name when a deletion is in progress, closing the one route that skips the journal guard.

Composition: this builds on the shrunk #2827 (full-hash compare, salvage-needed Eden removes refusing before any global lock with the finish-journal resume exception, and 120 s network-off Sapling bounds). Queue time keeps its own bound and any hold cap starts at acquisition, which is the interface #2824's future aggregate cap uses.

Reader skew: no new persisted fields and no lock-file format change. Old readers that barge can still starve a new writer, safely and with a bounded named refusal, until they upgrade; current-main writers announce on the same intent file and benefit; an old keep-mode writer cannot cycle with the new gate, though the heartbeat symptom persists for unupgraded writers in a mixed population.

# Acceptance Criteria

- T1 starvation, outcome-kind: readers hold shared under event control, a writer announces, then a post-announcement reader with a short explicit wait acquires on the old code and refuses by name at admission on the new code; the writer then acquires after the holders release.
- T2 atomicity: with a background shared holder, a reader paused between admission passage and its global flock keeps the writer's admission blocked until its global acquisition completes; on the old code the writer announces in the gap.
- T3 no pair held while queued: with the global lock held shared, a queued create, one direct keeper and a fenced finish each leave both pair members probe-free, and a lock-scope ledger counts zero pair holds overlapping global waits across the keeper family.
- T4 heartbeat during contention: under a looping reader stream, a queued create commits and a heartbeat with a generous wait records while the loop still runs; a short-wait heartbeat queued behind the create refuses naming another writer waiting.
- T5 writer death: a writer killed while queued at admission leaves the intent file blocking nobody, and a second writer acquires after the holders release.
- T6 config change during queue: a direct keeper queued while the configuration bytes are replaced refuses with the queueing-configuration text and writes nothing; a unit test pins parse and SHA from the same bytes.
- Re-entrancy: a direct child of a shared holder passes admission and completes while a writer waits; a token whose pid is not the presenter's parent queues and refuses; a grandchild inherits no token; a wedged reader makes the writer drop admission at the cap and refuse by name, after which a queued reader with a wait well above the cap is admitted; a capped fenced finish refuses keeping journal and seal, names `wrkslots recover`, and a following recover completes it.
- T8 reader bound: a pure helper test (defaulted returns the floor, explicit returns itself, explicit 0 returns 0) and a wiring test recording the wait each top-level reader hands to the lock.
- T9 refusal text: each template names lock, path, waited seconds, holder class and the retry remedy; no pid appears; the JSON object keeps exactly its current keys.
- Deletion probe: a scoped validation finish whose finish journal's deletion flock is held refuses by name before any journal write.
- Inverted existing tests are updated by name: the stuck-intent deferral test is replaced by the re-entrancy tests, the nested-reader test is preserved, and the Rust turnstile tests follow the deleted defer. All tests are event- or condition-based with no wall-clock verdicts, red on the current code as specified per test.
- The user guide's registry-lock section describes fair admission, the re-entrancy token, the intent cap, the reader floor and the named refusals, with no 10 s deferral text left.

# Notes

P1. Until this lands, the host-wide pause on wrkslots reads and retries stands: a reader stream can still starve writers, and a queued keeper still blocks configuration checks.

Deferred follow-ups, each its own issue when taken up: writer-against-writer ordering (#2835); bounds for the three unbounded terminal waits (salvage bundle, host-alias, deletion take); try-and-release restructuring of the pair and machine takes; counted lock re-entry; delegation-shape changes; Rust differential tests and the lock model extension; journal/pid holder listing and additive JSON fields. The existing product `/proc/locks` readers are put to the liaison against the owner's rule separately; this change does not extend them.

Landing checks: external lock-busy JSON consumers and host timer wrappers around defaulted readers are unverified at design time and are confirmed before landing; the JSON shape does not change, so the consumer check is confirmation only.

Worst case recorded for the overlap re-read: it runs inside lock-free prepare rounds, including the heartbeat's, where the heartbeat's 10 s lock bound does not apply. Raising its bound to the 300 s reader floor means a heartbeat prepare round that sights an overlap can wait up to 300 s for the mid-retirement writer to finish before its lock wait even starts; the fallback of reporting the first overlap finding is unchanged when that bound expires.
