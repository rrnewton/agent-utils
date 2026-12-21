---
title: 'runner-upgrade-blockers: the runners that refuse, and what each refusal is waiting for'
status: open
priority: 1
issue_type: epic
labels:
- farmd
- agentctl
- deployment
- runner-upgrade
created_at: 2026-12-20T06:09:22+00:00
updated_at: 2026-12-20T06:09:22+00:00
---

# Description

[galaxy-preview] This is slice 6 of #3102 runner-self-upgrade, and it's the honest half of the design: most long-running runners can't move safely yet, the core refuses them by name, and refused isn't a plan. The plan asked for each blocker to get its own issue. Only seven numbers below 3200 appeared nowhere in the survey recorded in #2966 release-key-custody, so this issue holds the blockers as separately closable sections until a coordinator assigns a number block to split them; splitting it is bookkeeping, and nobody should let that wait justify wiring an adapter around a refusal.

I checked the three findings that changed the shape of the work against `origin/main` `53ea063749`, because each one is easy to over- or under-state. An ungoverned farm worker really has no singleton lock, and [`host_custody.rs`](https://github.com/rrnewton/agent-utils/blob/53ea0637492452ed09cf655794d7224669727e0a/rs/farmd/src/host_custody.rs#L366) says in its own comment that a second live worker on one state directory would reap the first one's live job. Vibe-talk really does stay cacheless when another instance holds the message-cache lock ([`lifecycle.rs`](https://github.com/rrnewton/agent-utils/blob/53ea0637492452ed09cf655794d7224669727e0a/vibe-talk/src/cache/lifecycle.rs#L11)), which is why listener overlap is the wrong first move however much handoff would pay there. And the farm wire really is exact string equality over strict fields ([`lib.rs`](https://github.com/rrnewton/agent-utils/blob/53ea0637492452ed09cf655794d7224669727e0a/rs/farmd/src/lib.rs#L97)), so matching `farmd/wire/v4` doesn't make two commits interoperate. The full judgements are in [the survey](https://github.com/rrnewton/agent-utils/blob/07160fdfa57bfec4b2812fd8adb208c1d04aecaa/ai_docs/plans/2026-12-20-runner-self-upgrade.md#the-runner-survey), and the core's [`eligibility.rs`](https://github.com/rrnewton/agent-utils/blob/07160fdfa57bfec4b2812fd8adb208c1d04aecaa/rs/runner-upgrade/src/eligibility.rs) carries the same refusals in code.

## Why this number

The seven numbers for this set came from one survey below 3200 across 1,417 refs, all reachable history, 263 worktrees, commit bodies, issue contents and coordinator reservations, including plain-number reservations that a `#NNNN` grep alone would miss. #2966 release-key-custody records the method; only 2966, 3062 and 3095-3099 appeared nowhere, which is why this section holds eight blockers instead of eight issues. The farm sections carry the most detail because a parallel filing worked them out as slices of their own — maintenance verbs, reference-farm cutover, HTCondor and the portal last — and that order still holds when a coordinator splits them.

# Design

## 1. A singleton lock for the ungoverned worker, before anything farm-side

A second worker on one state directory must refuse while the first is alive, on the ungoverned path as firmly as the governed one already does. This is worth landing alone and first, because it's a live hazard today whether or not self-upgrade ever ships.

## 2. Farm maintenance verbs: drain on request, and prove it

This gates everything farm-side, because the refusals have nothing to do with signing. The queue server has no signal handler, accept-stop, connection drain or maintenance verb. The worker's veto stops claims, but startup reaps a predecessor's jobs instead of adopting them, and the launcher adopts no wrapper, claim or custody, so a crash leaves a node refusing work until a person proves containers gone. The governor is a thread inside the worker holding cgroup scope and ramp state, so it can only move with one.

Each runner gets maintenance verbs a supervisor can drive and a status that proves the drain rather than asserting it. Merge-queue's `drain-for-upgrade` is the contract to generalise — a request naming the daemon's pid, honoured only by that daemon, cleared by a successor at startup — though its sequence can't be copied as written, because workers resolve their own executable per attempt, so nothing may replace a mutable file under a running supervisor. Adoption or drain-and-exit is a decision per runner, made from evidence: drain-and-exit is far simpler and bounds an upgrade by the longest running attempt, which may be hours, while adoption removes that bound and takes on custody, leases, cgroup scopes and the governor's ramp state, which today restarts at the floor. Either answer is acceptable; a restart that quietly kills attempts isn't. The server is the easiest of the three, but a short same-wire restart inside a lease letting attempts continue is a claim nobody has proved, and proving it with real attempts is part of the work. A drain that can't finish inside its bound refuses as busy and leaves the runner serving, rather than escalating to a kill on its own. Coordinator clients need a writer-build gate, since reads reconcile and resubmit and a long-lived `wait` keeps doing so under an old binary, and helpers and wrappers are never upgraded separately.

## 3. Farm fleet activation and the queue server

Underneath the cutover sits an operator decision: exact-build agreement, additive-field tolerance, or a tested compatibility matrix. Exact wire is necessary and nowhere near sufficient. The recommendation to argue with is exact-build agreement, with dark staging doing the heavy lifting — every server and worker stages and verifies the same sequence well ahead, reports what it holds, and activation refuses until the whole fleet holds it, so the cutover is the documented whole-farm restart with the fetching and verifying already done. Tolerant fields and a matrix both buy rolling upgrades, and both are standing costs, so they're worth it once cutover windows actually hurt rather than before. A canary worker can test the worker half earlier only if the server can serve both builds, which is exactly the question above, and whether dark staging plus a drained cutover is acceptable indefinitely is the operator's to say.

Health means work, not a listening socket, so the soak runs a real bounded job through the new pair before retention collects anything. A candidate that fails anywhere rolls the fleet back rather than leaving a mixed one, the pre-upgrade state copy the wire comment already requires is taken before the flip and proved restorable, and a wire-bumping release refuses self-upgrade and names the coordinated procedure instead, on both sides. Long-lived coordinator clients are part of the fleet for this purpose. The tunnel, dashboard and tray aren't in this section: the tunnel is part of the worker's lease story, and the dashboard restarts cheaply once its token and port stop changing under it.

## 4. A quiesce verb for headless

Refresh waits for the wrapper to report idle, but nothing fences a new turn out between that answer and the restart. The control socket needs a quiesce verb, plus health that names the harness child rather than the wrapper alone.

## 5. A drain for the chat server

Vibe-talk refuses until it has a drain verb, a deferral while a voice call is open, an upgrade candidate that refuses a held cache lock instead of degrading, and a state contract — its migration ladder already refuses a file newer than the binary knows, so a ladder step could silently make rollback impossible. If a handoff proving ground is wanted, a stateless static server proves the socket mechanics and almost nothing about this one, where the socket isn't the hard part.

## 6. A census that fails closed

Script-wrapped commands, unknown subcommands, several `ExecStart`s, relative registries, timer-armed and detached processes, and interpreted runners are each invisible to at least one census today. The upgrade census has to see them or name them unknown, because removing a runner from the refused column should take a person's judgement, not a parser's blind spot. The recovery supervisor, team driver and inbox watch have no unit or health file a supervisor knows about, and armed timers capture the binary and argv when they're set.

## 7. Python runners, the local CI hub, tray and Windows

The "binary" for a Python runner is an interpreter, a mutable checkout and installed dependencies, and pinning all three together is a different transaction from a version directory. The operator choice is to pin them as one artifact, convert the pollers to timers, or leave them to the checkout and say so. The local CI hub's Rust read core looks one-shot while its primary edition is a long-lived Python runner with no drain verb or heartbeat. No tray adapter, Windows client or Windows worker stands on main today — the tray is a typed `--once` state and the Windows installer puts the worker in a Linux environment — and in-flight tray adapters don't change that judgement until they land with a supervisor, so the pointer-file layout stays preparation and its test covers the transaction shape, not real file locking or antivirus interference.

## 8. HTCondor nodes and the install portal, last

These move only after the reference farm proves fleet cutover where this tree owns both ends, because an external scheduler is the wrong place to learn the mechanics. An HTCondor pool puts our binary in several places at once — the host launcher, the wrapper a startd container runs per attempt, the capacity ad, and a configured binary path the pool templates bind-mount read-only — while the scheduler itself runs from a digest-pinned image that isn't ours to self-upgrade. The node's store stages dark like any other runner, and activation works with the scheduler rather than around it: the node stops taking matches first, through the scheduler's own drain, with the capacity ad going stale or vetoed so matchmaking agrees. Running attempts then finish under the version they started from, because the bind mount names a version directory instead of a mutable file, and only then do the launcher and the pool configuration flip together, since a new launcher serving an old wrapper is a mixed pair nobody tested. Regenerating pool templates from the inventory is part of activation rather than a chore someone remembers afterwards, and the templates shouldn't be able to name a version the store doesn't hold.

The portal needs two separate things, and the first matters even if the second waits. What it serves must become signed releases, with an installer that verifies a manifest against an enrolled keyring rather than today's hash header computed from the same file on the same channel, which proves the transfer arrived intact and nothing about who built it. That also makes the portal a mirror of the static source rather than a rival root of trust. Upgrading the portal itself comes second, and it needs the Python answer in section 7 plus a request drain and a statement about what a restart does to a registration in flight, since registration is the ceremony people notice breaking. #3139 htcondor-standing-pool owns the generated pool this section flips, and #3130 account-presence owns registration; neither blocks staging work, but activation shouldn't be designed against a pool shape that's still moving.

# Acceptance Criteria

- [ ] A coordinator assigns numbers and each section above becomes its own issue, or lands under this one with its section closed by the commit that delivered it. This issue doesn't close while a section is merely described.
- [ ] The ungoverned worker refuses a live predecessor by name, with a test that starts two workers on one state directory and proves the first one's jobs survive.
- [ ] No eligibility entry moves from refuse to a mode without the blocker test that proves the move — adoption or drain-and-exit, quiesce fencing a new turn, a held cache lock refusing, a census naming every unit it can't classify.
- [ ] The farm fleet decision and the Python decision are recorded by the operator, including what dark staging plus a drained cutover costs if that's the indefinite answer.
- [ ] Server, worker and launcher each accept a pid-bound drain, stop taking new work, and report what's still in flight until nothing is. The proof is causal — a running attempt finishes and its result lands — a stale request doesn't drain a successor, and a server restart inside a lease either lets attempts continue or the design says plainly that it doesn't.
- [ ] One real farm stages one sequence dark on every machine and cuts over under operator supervision, with activation refusing while anyone's missing it, a real job claimed and reported on the new build, and the old procedure written down as the fallback before it starts.
- [ ] One execute node stages dark, drains through the scheduler with attempts running, and flips launcher, wrapper, capacity ad and generated pool configuration to one version with no mixed pair observable. The portal serves signed manifests its installers verify, and a tampered binary with a matching hash header still refuses.
- [ ] The plan's survey table and the core's eligibility table still agree after each blocker lands, since a plan that drifts from the code is how a refused runner gets wired by accident.

# Notes

Sections 1, 4 and 6 are worth doing on their own merits and don't need #2966 release-key-custody. Section 2 can run beside #3062 runner-release-tooling once #3095 runner-build-identity names the build a drain drained, since the supervisor adapter's shape already stands in the core. The rest shouldn't start before #3096 between-runs-self-upgrade proves the trust path, because adoption work designed against an unproved transaction would likely have to be redesigned, and section 8 follows section 3 deliberately.
