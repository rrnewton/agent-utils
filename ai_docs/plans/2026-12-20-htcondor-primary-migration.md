# #425 farmd-htcondor-primary: Inventory, Mapping, and Migration Plan

[gemini neon] Living plan for migrating `farmd` to HTCondor as its primary
scheduler backend while deprecating/archiving the built-in reference queue
(`#425`), lowering inter-job dependencies to HTCondor DAGMan (`#424`), and
exposing queue-starvation health (`#423`).

Builds on [`2026-12-16-farm-ci-htcondor-replan.md`](2026-12-16-farm-ci-htcondor-replan.md)
and [`common/docs/farmd/HTCONDOR.md`](../../common/docs/farmd/HTCONDOR.md).
Nothing here switches a live farm; every rollout step requires an explicit
test-pool proof first.

---

## 1. Inventory of Live Reference-Scheduler Capabilities

What operators, workers, trays, dashboards, and submitters actually use from
`farmd` today, and what already exists in `rs/farmd/src/htcondor.rs`:

| Capability | Today (Reference Backend) | Status in `htcondor.rs` | Target HTCondor Mapping |
|---|---|---|---|
| **Job submit & idempotency** (`submit`) | `server.rs` durable job record + idempotency key + input blob upload | **Implemented** (`HtCondorScheduler::submit` writes record + CAS blob + `condor_submit`) | `condor_submit` via `farmd` coordinator; coordinator owns `job.json` + idempotency key; HTCondor owns queue & dispatch. |
| **Job status & explanations** (`status`, `wait`) | `server.rs` `status` + `explain` | **Implemented** (`condor_q` reconciled into `job.json`, `explain` against startd ads) | Reconcile `condor_q` + DAGMan node status (`JobStatus`, `HoldReason`, `DAGNodeName`, `DAGParentNodeNames`) into `farmd/job/v1`. |
| **Queue inspection** (`queue`) | `server.rs` `queue` (jobs + workers) | **Implemented** (`condor_q` + `condor_status` filtered by `inventory`) | `condor_q -json` + `condor_status -json` behind coordinator; add `waiting`/`blocked` states for `#424` DAG nodes. |
| **Job cancel** (`cancel`) | Tombstone read by worker on lease renewal | **Implemented** (`condor_rm`) | `condor_rm` on cluster/proc ID (or DAG cluster ID to abort a graph). |
| **Artifact & log collection** (`collect`) | `server.rs` CAS blobs + job log, verified by SHA-256 | **Implemented** (quarantined per-attempt upload bundle -> coordinator CAS + hash check) | Keep coordinator CAS + quarantined upload + SHA-256 verification on `collect`; HTCondor transfers only the small job envelope and output bundle. |
| **Worker registration & presence** | Worker `claim` heartbeat -> `workers/<id>.json` | **Implemented** (`condor_status` startd ads + `pool-check` + `STARTD_CRON` capacity ad) | Startd ClassAds (`FarmNode`, `FarmDataTier`, `FarmProfiles`, `FarmReadyProfiles`, `FarmVetoed`, `LastHeardFrom`) authenticated via per-node `IDTOKENS` (advertise+read scope). |
| **Desktop presence, GPU, & Full/Light/Pause budget** | Tray writes `presence.json` (`farmd/presence/v1`); worker scales advertised CPU/RAM/GPU (100% idle, 50% active/Light, 0% Paused) and sets `vetoed` | **Gap (partial)**: `capacity-ad` emits `FarmVetoed` + governor band, not yet tray `presence.json` budget/GPU | Extend `farmd htcondor capacity-ad` (`STARTD_CRON`, 15 s cadence) to read `presence.json` + GPU VRAM and publish `FarmMode`, `FarmPresence`, `FarmBudgetPercent`, `FarmBudgetReason`, `FarmTotalGPUMemoryBytes`, `FarmFreeGPUMemoryBytes`, `FarmVetoed`. Startd `START` / `SUSPEND` / `PREEMPT` expressions honor them directly (see Section 2). |
| **Health, tray, & dashboard** (`health`, `worker-jobs`, `job-log`) | `server.rs` HTTP `/farm-api/v1/wire` -> `health` + `worker-jobs` + `get-log` | **Partial**: `HtCondorScheduler::health_snapshot` works locally via `--backend-config`; WAN HTTPS `/farm-api/v1/*` currently wraps only reference `server.rs` | Run a thin **coordinator API gateway** (same `/farm-api/v1/{challenge,redeem,wire,releases}` HTTPS contract + pinned Ed25519 key + client tokens) backed by `dyn Scheduler` (`HtCondorScheduler`), so Windows/Linux trays, dashboards, and `farmd1_` pairing codes work unchanged over WAN HTTPS! |
| **Queue-starvation health (`#423`)** | Not yet implemented | Not yet implemented | Add `Scheduler::queue_health()` (`farmd status --queue-health`, JSON) reporting runnable queued slot-hours (excluding DAG-blocked/waiting nodes), running jobs, idle claimable slots, and online capacity. Implement on `HtCondorScheduler` first. |
| **Inter-job dependencies (`#424`)** | Not implemented (deprecated on reference) | Not yet implemented | Add `Scheduler::submit_graph(manifest)` validating acyclicity at submit, lowering nodes to `.sub` files + edges to a `.dag` (`PARENT a CHILD b`, `RETRY`, `VARS`), submitting via `condor_submit_dag`, and reading DAGMan `.dagman.out` / `condor_q` for `waiting` vs `blocked (parent failed)` states. |
| **Signed self-update (`releases`)** | `server.rs` serves signed `/farm-api/v1/releases` + wire `releases`; worker/tray verify Ed25519 + SHA-256 and swap atomically | **Needs HTCondor separation** (see Section 3) | Keep signed `/farm-api/v1/releases` on the coordinator API gateway for host `farmd` binaries (trays + host `farmd htcondor launcher`); keep HTCondor container images digest-pinned and upgraded separately. |

---

## 2. Desktop Policy Expressions in HTCondor (`Full` / `Light` / `Pause` / Idle)

To enforce the owner's desktop budget rule (100% CPU & GPU when idle + Full,
50% when active or Light, 0% when Paused) natively inside HTCondor:

1. **Host `STARTD_CRON` (`farmd htcondor capacity-ad`)** runs every 15 s on the
   execute host, reads `presence.json` (written by the Windows or Linux tray)
   and the worker config, and emits ClassAd attributes:
   - `FarmVetoed = true|false` (true when Paused or veto file exists)
   - `FarmMode = "full"|"light"|"paused"`
   - `FarmPresence = "idle"|"present"|"paused"|"unknown"`
   - `FarmBudgetPercent = 100|50|0`
   - `FarmBudgetReason = "desktop-idle"|"desktop-active"|"light-mode"|"paused"|"presence-stale"|"presence-missing"`
   - `FarmMaxCpus = floor(TotalCpus * FarmBudgetPercent / 100)`
   - `FarmMaxGPUMemoryBytes = floor(TotalGPUMemoryBytes * FarmBudgetPercent / 100)`
   - `FarmCapacityObserved = <epoch_secs>`
2. **Startd policy expressions** (partitionable slot):
   - `START` requires:
     - `FarmVetoed =!= true`
     - `(time() - FarmCapacityObserved) < 120` (fail closed if cron is stale)
     - `TARGET.FarmDataTier` / `FarmReadyProfiles` / `FarmBudgetPercent > 0`
     - `(TotalSlotCpus - Cpus + TARGET.RequestCpus) <= FarmMaxCpus` (never claim past 50% when active/Light or 100% when idle!)
   - `PREEMPT` / `SUSPEND`:
     - Optional graceful yield on backfill/soak jobs when `FarmVetoed == true` (Paused) or when active user returns and running CPU exceeds `FarmMaxCpus` (`WantVacate = true` for `FarmClass == "backfill"` / `"soak"` so foreground `ci` jobs finish cleanly while background jobs yield).
3. **Host `farmd htcondor launcher` backstop**: re-checks `presence.json` and
   CPU/GPU budget before spawning each sibling job container, refusing any
   stale match cleanly before consuming an attempt.

---

## 3. Self-Update Architecture Under HTCondor

Under HTCondor there are two distinct artifacts on each execute host:

1. **The host `farmd` binary** (runs the desktop tray/dashboard AND the host
   `farmd htcondor launcher` + `capacity-ad` cron):
   - **Self-updates automatically** via the exact same signed
     `GET /farm-api/v1/releases` + `/farm-api/v1/releases/<platform>` endpoint
     served by the coordinator HTTPS gateway (verified against the pinned
     Ed25519 `server_key` + SHA-256).
   - **Idle gate**: `farmd htcondor launcher` checks its active-attempt table
     (`in_flight == 0`) before swapping `~/.local/bin/farmd` + `.prev` + health
     probe (`--version` + `ping`) + `execv` restart, so a running job container
     is never interrupted.
   - **Opt-out**: `"auto_update": false` in `worker.json` or `client.json`.
2. **The HTCondor daemon containers** (central manager/schedd container on the
   coordinator, startd/starter container on each execute host):
   - **Pinned by image digest**, never auto-mutated in place (a silent Condor
     minor upgrade can change ClassAd/negotiator behavior).
   - Upgraded deliberately via reviewed digest bumps in the pool templates
     (`farmd htcondor pool-templates`) and drained/restarted per node with
     `condor_drain`.
   - The `farmd` binary inside the startd container (`USER_JOB_WRAPPER`) is
     bind-mounted read-only from the host's `~/.local/bin/farmd` (static musl
     binary), so when the host `farmd` self-updates while idle, the next job's
     wrapper automatically runs the new static binary without rebuilding the
     Condor container!

---

## 4. Phased Migration Plan & Test Pool Bring-Up

1. **Step 1 — Inventory & Mapping (this document)**: complete.
2. **Step 2 — Disposable Test Pool (no live farm changes)**:
   - Stand up a two-container Podman HTCondor test pool using digest-pinned
     `htcondor` (`26.1.0-el9`, `sha256:73f9350b698a73aa5a2fbed9a9410b2c9dcdab1adf8769d0a3908100e59cb2b9`)
     with separate central-manager/schedd and startd containers, IDTOKENS
     (keyless execute node), host `farmd htcondor launcher`, and `capacity-ad`
     reading a fixture `presence.json`.
   - Prove: (a) `farmd htcondor pool-check` green, (b) submit + collect a
     sibling container job, (c) `FarmBudgetPercent` drops from 100% -> 50% -> 0%
     as `presence.json` switches idle -> active -> paused, (d) `farmd health`
     reports the exact same tray/dashboard states as the reference backend.
3. **Step 3 — Coordinator HTTPS Gateway over `dyn Scheduler` + Queue Health (`#423`)**:
   - Wire `/farm-api/v1/{challenge,redeem,wire,releases}` to `HtCondorScheduler`
     so existing Windows/Linux trays and dashboards connect seamlessly.
   - Implement `farmd status --queue-health` (`#423`) on `HtCondorScheduler`.
   - Run side by side with the live reference farm during overlap, then retire
     the reference scheduler from the live farm after owner sign-off.
4. **Step 4 — DAGMan Dependencies (`#424`)**:
   - Extend `Scheduler` trait with `submit_graph` + DAG node status parsing.
   - Lower submitted graphs to HTCondor `.dag` + `condor_submit_dag`.
   - Acceptance test: 3-stage test graph (2 producers -> 1 consumer -> 1
     evaluator) runs in order; a failed producer blocks its consumer and
     evaluator in the dashboard (`blocked (parent failed)`).
