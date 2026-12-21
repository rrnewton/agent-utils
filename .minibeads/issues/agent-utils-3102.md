---
title: 'runner-self-upgrade: runners should take signed releases themselves, and refuse the moves that would lose work'
status: open
priority: 0
issue_type: feature
labels:
- farmd
- agentctl
- deployment
created_at: 2026-12-20T05:47:06+00:00
updated_at: 2026-12-20T05:47:06+00:00
---

# Description

[galaxy-preview] Owner P0 (request 321). Long-running runners in this tree only move when a person or a coordinator moves them: farmd's documented upgrade is the whole farm drained by veto and restarted on one commit, agentctl's services rebuild snapshots locally on the host that runs them, and everything else waits for whoever started it. Self-upgrade is the ask. This issue tracks the survey and the dark core; it doesn't ask for a live rollout, because most runners can't move safely yet and the design says which ones and why.

The survey, in `ai_docs/plans/2026-12-20-runner-self-upgrade.md`, checked `origin/main` `53ea063749` runner by runner. The reusable half is real: immutable services snapshots with proved reuse, an atomic link swap, health-gated rollback that re-checks the old service, farmd's canonical manifest encoding, and merge-queue's pid-bound `drain-for-upgrade`. The missing half is just as definite. Nothing signs a release, no deployed binary knows its target triple, no Rust code downloads our own artifacts, no listener handoff or socket activation exists anywhere, and nothing remembers a release that failed its soak, so a bad candidate can be retried by every timer forever.

Three surveyed facts changed the shape of the work. An ungoverned farmd worker has no singleton lock, and a second worker on one state directory reaps the first one's live jobs; the governed path refuses a live predecessor and kills only a dead one's attempts, but neither adopts anything. Vibe-talk isn't the handoff proving ground it looks like, because a second process that finds the message-cache lock held degrades to cacheless and keeps serving. And there's no Windows client, tray adapter or worker today — the tray is a typed `--once` state, farmd is Unix throughout, and the Windows installer puts the worker in a Linux environment — so the Windows layout in the core is preparation, not a migration.

## Why this number

#3189 was the assigned number and it isn't free. Issue and comment files in all reachable history across 1,403 refs, ref names, every commit message, the current tree's prose, and 261 registered worktrees show 3188-3193 taken in flight and 3194-3199 landed, while 3181, 3177, 3176, 3175 and the 3132-3170 gaps are likewise in flight, 3174 is reserved in prose for single-disk-steward, and 3054 was left for a suggested audit. #3102 is the highest number below 3200 that appears in none of those places; 3062 and 3095-3099 are the others that don't appear at all.

# Design

The plan document carries the design. In short, a release arrives as a signed manifest naming its runner, target triple, commit, version, monotonic sequence, exact wire, state schema and every file's path, digest, size and executable bit. The engine verifies the signature and all of local policy before it fetches a file, hashes each file as it lands in an immutable version directory, and only then lets a supervisor adapter execute anything — not a version probe, not a plugin check. That deliberately breaks with the snapshot builder, which asks a locally compiled binary for its commit, because bytes that arrived over a channel are a different trust story.

The store keeps versioned directories, one pointer flipped in a single atomic move, a journal of the transaction's step, and a floor: the highest sequence whose flip ever happened. Nothing at or below the floor installs again, including the release that just failed health and anything a source offers after a rollback. Commit hashes don't order themselves and semantic versions don't move monotonically, so the signed sequence carries the decision, a proved side branch refuses however high its number, and the outcome says plainly when nothing local could judge ancestry. The old version isn't deleted until the candidate proves healthy, and completion is recorded before the deletion starts. Windows gets versioned directories, a pointer file instead of a link, and cleanup deferred to the next start, so a running executable is never overwritten or deleted.

Eligibility fails closed in code. Merge-queue serve drains; the chat bridge, both watchers, pollers and static servers restart; timers and one-shots swap between runs; and everything else refuses with its blocker named, unrecognized units included. The worker and launcher refuse until adoption exists, the chat server refuses until it has a drain verb and a cache-lock refusal, Python runners refuse because an interpreter plus a checkout isn't a binary, and no runner holds the handoff mode yet, though the transaction keeps the state for the day one does.

# Acceptance Criteria

This slice:

- [x] Every runner surveyed against committed code — farm server, worker, launcher, governor thread, coordinator clients, portal, tunnel, dashboard, tray and Windows; agentctl's five kinds plus the unrecognized population; the chat server and its sidecar; Python daemons; timers, one-shots, validators and static servers — each with drain, handoff, restart, between-runs or refusal, and the state and health signal behind the judgement.
- [x] A dark library core that nothing depends on, with the signed manifest, canonical encoding, release keyring with rotation and revocation, an authenticated source abstraction that ships no fetcher, immutable staging with fsync, journaled drain and handoff states, the atomic flip, health before deletion, automatic rollback, startup recovery, and the pointer-file layout.
- [x] Causal tests written for tampered bytes at the same length, a rewritten manifest, a revoked key, the wrong triple, downgrade and side-branch refusals, a mixed or missing wire, the worker and launcher refusing before the source is asked, unhealthy rollback keeping the old version, healthy-then-delete, deferred Windows cleanup, and recovery after an unproved flip.
- [ ] Those tests run. Nothing compiled this crate yet; the farm owes the first build, clippy pass and test run, and the validation graph has the node waiting.

Before anything is wired:

- [ ] The operator decides who holds the release key, one signer or a threshold, how revocations travel, who issues sequences, retention past the health gate, channels and soak, farm fleet activation, what health means per runner, the Python runners, and whether the runner or a stable supervisor drives the upgrade. The plan lists them with their consequences.
- [ ] Release tooling and an authenticated source exist, and a runner can stage and verify a release it never activates.
- [ ] Every health surface, advertisement and heartbeat names its build, because an upgrader that can't see which build is serving is guessing.
- [ ] One between-runs runner moves end to end, then merge-queue serve, then the agentctl kinds that restart well. The blockers — worker singleton lock and adoption, headless quiesce, chat-server drain, a census that fails closed — get their own issues.

# Notes

No live runner changed behaviour for this slice, no standing process was touched, and no release was published. The core doesn't fetch over a network, know what a unit file is, migrate state, or coordinate a fleet.

The farm's wire deserves its own sentence, because it's the easiest thing here to over-trust. `farmd/wire/v4` is exact string equality in four places, which the core mirrors by refusing a release that names any other wire or none. Matching the string still doesn't make two commits interoperate, since strict field refusal means a newer worker's new field fails an older same-wire server's claim parsing. Fleet activation needs exact-build agreement, additive-field tolerance, or a tested matrix, and that's a decision for the farm rather than a check this crate can add.
