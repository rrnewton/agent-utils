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
| **Worker registration & presence** | Worker `claim` heartbeat -> `workers/<id>.json` | **Implemented** (`condor_status` startd ads + `pool-check` + `STARTD_CRON` capacity ad) | Startd ClassAds (`FarmNode`, `FarmDataTier`, `FarmProfiles`, `FarmReadyProfiles`, `FarmVetoed`, `LastHeardFrom`) authenticated via per-node `IDTOKENS` (`ADVERTISE_STARTD, ADVERTISE_MASTER` only; explicit `DENY_READ`). |
| **Desktop presence, GPU, & Full/Light/Pause budget** | Tray writes `presence.json` (`farmd/presence/v1`); worker scales advertised CPU/RAM/GPU (100% idle, 50% active/Light, 0% Paused) and sets `vetoed` | **Gap (partial)**: `capacity-ad` emits `FarmVetoed` + governor band, not yet tray `presence.json` budget/GPU | Extend `farmd htcondor capacity-ad` (`STARTD_CRON`, 15 s cadence) to read `presence.json` + GPU VRAM and publish `FarmMode`, `FarmPresence`, `FarmBudgetPercent`, `FarmBudgetReason`, `FarmTotalGPUMemoryBytes`, `FarmFreeGPUMemoryBytes`, `FarmVetoed`. Startd `START` / `SUSPEND` / `PREEMPT` expressions honor them directly (see Section 2). |
| **Health, tray, & dashboard** (`health`, `worker-jobs`, `job-log`) | `server.rs` HTTP `/farm-api/v1/wire` -> `health` + `worker-jobs` + `get-log` | **Partial**: `HtCondorScheduler::health_snapshot` works locally via `--backend-config`; WAN HTTPS `/farm-api/v1/*` currently wraps only reference `server.rs` | Run a thin **coordinator API gateway** (same `/farm-api/v1/{challenge,redeem,wire,releases}` HTTPS contract + pinned Ed25519 key + client tokens) backed by `dyn Scheduler` (`HtCondorScheduler`), so Windows/Linux trays, dashboards, and `farmd1_` pairing codes work unchanged over WAN HTTPS! |
| **Queue-starvation health (`#423`)** | Not yet implemented | **Implemented & proven live** (`farmd status --queue-health`, `farmd/queue-health/v1`) | Implemented on `HtCondorScheduler`: reports runnable queued slot-hours (excluding DAG-blocked/waiting nodes), running jobs, idle claimable slots, online capacity, and `OK`/`WARN`/`ALERT` grades. |
| **Inter-job dependencies (`#424`)** | Not implemented (deprecated on reference) | **Implemented & proven live** (`farmd submit --graph`, `farmd status --graph`) | Validates acyclicity at submit, lowers nodes to `.sub` + edges to `.dag` (`PARENT a CHILD b`, `RETRY`, `VARS`), submits via `condor_submit_dag`, and reconciles active DAG node jobs live into `waiting` / `queued` / `running` / `succeeded` / `failed` / `blocked`. |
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
     served by the coordinator HTTPS gateway, verified against the client's
     pinned **offline Ed25519 release-signing key(s)** (`release_keys`,
     separate from the server's transport `server_key`) + SHA-256.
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
2. **Step 2 — Disposable Test Pool (no live farm changes) — DONE (2026-12-20, `0.50.1` + `0.52.1`)**:
   - Stood up a local loopback two-container Podman HTCondor 26.1.0 pool
     (`srv1` + `ep1`, digest-pinned `htcondor` image, IDTOKENS keyless execute
     node, host `farmd htcondor launcher` inside a `Delegate=yes` systemd user
     scope, `capacity-ad` reading `presence.json`) from unmodified
     `farmd htcondor pool-templates`.
   - Verified live:
     - `farmd htcondor pool-check` reached `{"ready": true}` in 4 s (`ep1`
       `data_tier: internal`, `reasons: []`).
     - 3-stage happy DAG (`p1` + `p2` -> `consumer` -> `eval`, `graph-000001`):
       `p1`/`p2` ran in parallel while `consumer`/`eval` stayed `waiting`, then
       `consumer` ran and succeeded, then `eval` ran and succeeded (`all succeeded`).
     - Failed-parent DAG (`bad_parent` -> `blocked_child`, `graph-000002`):
       `bad_parent` failed and `blocked_child` transitioned cleanly to `blocked`.
     - `farmd status --queue-health` reported `grade: "ALERT"`,
       `queued_blocked: 1`, `queued_runnable: 0`,
       `reasons: ["only-blocked-jobs", "queued-below-alert-threshold"]`.
   - All temporary pool state and containers torn down; HTCondor remains
     strictly off the public internet until Section 5 passes.
3. **Step 3 — Coordinator HTTPS Gateway over `dyn Scheduler` + Queue Health (`#423`) + Dual Revocation (Section 5.3) — CODE COMPLETE (`0.53.0`; live farm NOT switched)**:
   - Wired `farmd serve --backend-config FILE` to front `HtCondorScheduler` over
     `/farm-api/v1/{challenge,redeem,wire,releases}` (`ping`, `health`, `queue`,
     `status`, `cancel`, `queue-health`, `graph-status`, `submit-graph`,
     `worker-jobs`) so Windows/Linux trays and dashboards connect seamlessly.
   - Implemented `farmd status --queue-health` (`#423`) on `HtCondorScheduler`.
   - Implemented dual revocation (`farmd token revoke --htcondor-revoke-file ...
     --htcondor-domain ... [--condor-reconfig ...]`).
   - Remaining before any live farm switch: Section 5.1 TLS cert verification
     on WAN `9618/tcp`, Section 5.4 host firewall + negative-control tests, and
     explicit owner sign-off.
4. **Step 4 — DAGMan Dependencies (`#424`)**:
   - Extend `Scheduler` trait with `submit_graph` + DAG node status parsing.
   - Lower submitted graphs to HTCondor `.dag` + `condor_submit_dag`.
   - Acceptance test: 3-stage test graph (2 producers -> 1 consumer -> 1
     evaluator) runs in order; a failed producer blocks its consumer and
     evaluator in the dashboard (`blocked (parent failed)`).

---

## 5. Security Architecture & Internet Go-Live Gate (HIGH-8)

**HTCondor remains strictly off the public internet (local test pool only)
until every item in this gate is implemented and verified by negative-control
tests.**

### 5.1 Mandatory Authentication, Encryption, Integrity, and Cipher Pinning
- Every daemon (central manager, schedd, and all execute nodes) enforces:
  - `SEC_DEFAULT_AUTHENTICATION = REQUIRED`
  - `SEC_DEFAULT_ENCRYPTION = REQUIRED`
  - `SEC_DEFAULT_INTEGRITY = REQUIRED`
  - `SEC_DEFAULT_CRYPTO_METHODS = AES` (no weaker fallback cipher negotiation)
  - `SEC_DEFAULT_AUTHENTICATION_METHODS = IDTOKENS` (plus TLS/SSL server
    certificate verification for WAN connections over `9618/tcp` when exposed,
    so execute nodes verify the central manager's identity before presenting an
    IDTOKEN)
  - `SEC_ENABLE_REMOTE_ADMINISTRATION = False`
  - `SEC_ENABLE_TOKEN_REQUEST = False`
  - `SEC_ENABLE_TOKEN_FETCH = False`
  - `SEC_ACCEPT_CAPABILITY_TOKENS = False`
- **Explicitly forbidden**: `ANONYMOUS`, `CLAIMTOBE`, `FS`, `FS_REMOTE`, and
  any IP- or CIDR-based `ALLOW_*` wildcard (`*`, `10.*`, etc.).

### 5.2 Least-Privilege Scopes, Explicit Denies, and Scoped Collector Requirements
- Per-node IDTOKENs are minted with **only** `ADVERTISE_STARTD` and
  `ADVERTISE_MASTER` (never `READ`, `WRITE`, `DAEMON`, `ADMINISTRATOR`,
  `CONFIG`, `NEGOTIATOR`, or `OWNER`).
- Explicit deny overrides are generated into every pool config (`rs/farmd/src/pool.rs`):
  - `DENY_ADMINISTRATOR = *`
  - `DENY_CONFIG = *`
  - `DENY_OWNER = *`
  - `DENY_READ = <execute-node-identities>`
  - `DENY_WRITE = <execute-node-identities>`
  - `DENY_DAEMON = <execute-node-identities>`
  - `DENY_NEGOTIATOR = <execute-node-identities>`
- `COLLECTOR_REQUIREMENTS` never permits an unscoped
  `TARGET.AuthenticatedIdentity is undefined`; the collector's own internal
  self-ad clause is tightly scoped to the server's own FQDN/pool name, and
  every execute-node identity is pinned to its own exact `<node>.<domain>`
  slot/startd `TARGET.Name` regex.
- `STARTER_DISABLE_USER_SUPPLIED_TRANSFER_PLUGINS = True` and
  `IGNORE_INVALIDATE = True` remain mandatory.

### 5.3 Unified Enrollment and Dual Revocation
- **Enrollment**: A single portal-authorized flow binds each machine ID to its
  owning account (CRIT-1), mints a one-time pairing token, and upon redemption
  at `/farm-api/v1/redeem` atomically issues:
  1. The node's `farmd` API token (for health/presence/releases), and
  2. The node's scoped HTCondor `IDTOKEN` (`ADVERTISE_STARTD, ADVERTISE_MASTER`)
     with a bounded expiry/rotation window.
- **Dual Revocation**: Revoking a worker ID must atomically:
  1. Delete its `farmd` token and all pending `pairings/` records (HIGH-4), AND
  2. Append `<node>@<domain>` (and `<node>-bg@<domain>`) to a durable
     HTCondor revocation drop-in (`DENY_ADVERTISE_STARTD`,
     `DENY_ADVERTISE_MASTER`, `DENY_CLIENT`, `DENY_READ`) and invoke
     `condor_reconfig` so active HTCondor sessions are terminated immediately.

### 5.4 Host Firewall Policy (Before WAN Exposure)
- `22/tcp`: SSH key-only (`PasswordAuthentication no`, restricted source IPs
  where feasible).
- `443/tcp` and `80/tcp`: restricted at the host firewall to the CDN/proxy
  origin ranges (no direct origin bypass around edge protections).
- `9618/tcp` (`condor_shared_port`): closed at the host firewall until this
  entire Section 5 security gate passes (including automated negative controls
  proving unauthenticated/wrong-scope/revoked tokens are refused on `9618/tcp`).
  All other HTCondor ports remain bound to loopback/private container networks
  behind `USE_SHARED_PORT = True`.
