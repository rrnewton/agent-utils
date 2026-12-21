---
title: 'runner-build-identity: every health surface names the build that is serving'
status: open
priority: 1
issue_type: feature
labels:
- deployment
- runner-upgrade
created_at: 2026-12-20T06:09:22+00:00
updated_at: 2026-12-20T06:09:22+00:00
---

# Description

[galaxy-preview] This is slice 2 of #3102 runner-self-upgrade. An upgrader that can't see which build is serving is guessing about both eligibility and success, and today almost nothing reports its build: workers don't advertise a version, heartbeats and health bodies lack a commit, the chat plugins don't carry build-stamp at all, and no deployed binary can say which target triple it is. Merge-queue serve has the one real upgrade drain in the tree and still doesn't report its own build, which tells you how easily this gets skipped.

The survey in [the plan](https://github.com/rrnewton/agent-utils/blob/07160fdfa57bfec4b2812fd8adb208c1d04aecaa/ai_docs/plans/2026-12-20-runner-self-upgrade.md#the-runner-survey) names the surfaces runner by runner, and I spot-checked its claims on `origin/main` `53ea063749` rather than copying them: the merge-queue crate depends on build-stamp while its heartbeat carries no commit, the farm wire is exact string equality with strict fields throughout ([`lib.rs`](https://github.com/rrnewton/agent-utils/blob/53ea0637492452ed09cf655794d7224669727e0a/rs/farmd/src/lib.rs#L97)), and a services snapshot records no triple. That last point matters for design, because adding a field to a strict wire isn't a harmless annotation — a newer worker's new field can fail an older same-wire server's parsing, so farm advertisement changes need the compatibility story in #3099 runner-upgrade-blockers, or a surface that isn't the strict claim path.

## Why this number

The seven numbers for this set came from one survey below 3200 across 1,417 refs, all reachable history, 263 worktrees, commit bodies, issue contents and coordinator reservations; #2966 release-key-custody records the method. Only 2966, 3062 and 3095-3099 appeared nowhere.

# Design

1. One identity shape, shared rather than restated per runner: version, full commit, target triple, wire and state schema where the runner has them, and an honest state for unstamped or dirty builds. The release sequence joins it only for a runner an upgrade store manages, since an unmanaged build honestly hasn't got one. The embedded commit a clean archive build names wins over a stamp beside the executable, and build-stamp stays a cross-check rather than an authority, since hash-binding proves a stamp describes these bytes and not who wrote either.
2. The farm rollout is two phases, readers first, because emitting first breaks the fleet in the direction the upgrade needs to travel. First every reader accepts the identity and ignores it where it has no use for it, and that reader build reaches the whole fleet through the ordinary coordinated upgrade; only then does a second build populate the field. Durable records get the same care, because a record a newer binary wrote can make rollback need the pre-upgrade state copy.
3. Every health surface, advertisement and heartbeat in the survey carries it, including `--version`, the dashboard's view of its peers, plugin manifests, and the launcher's and portal's equivalents where they exist. A surface that can't change safely yet gets named here with its blocker, not silently skipped.
4. The triple comes from the build itself, the way the dark crate's build script compiles in Cargo's `TARGET`. A file name isn't evidence, and a deployed binary can't assume a compiler is present to ask.
5. Health checks can require an exact build, so an adapter can prove the candidate is the process answering rather than a predecessor that never died. Exact pid checks already exist for the chat bridge; identity is the half they can't provide.

# Acceptance Criteria

- [ ] An inventory in the plan lists every surveyed runner's health, advertisement and heartbeat surfaces, each now carrying version, commit and triple or named with the blocker that stops it.
- [ ] Tests prove the reported identity matches the binary that produced it, including an unstamped or dirty build reporting that state rather than inventing a commit.
- [ ] A mixed-pair test proves the order: an old emitter against a new reader works, a new emitter against a reader from the first phase works, and the test names why a new emitter against today's reader would refuse. No strict wire or durable record gains a field without that argument.
- [ ] A wire or build mismatch refuses by name on both sides of the farm handshake, rather than leaving today's malformed-proof error to explain a version problem.
- [ ] A binary built from a clean archive reports the commit and triple its manifest claims, checked against the manifest rather than against itself.
- [ ] Operator-facing status shows the build where a person already looks for health, so this is useful before any runner upgrades itself.

# Notes

This slice doesn't depend on #2966 release-key-custody and shouldn't wait for it. It does gate #3097 merge-queue-self-upgrade and #3098 agentctl-self-upgrade in practice, because their health proofs need to name the candidate.
