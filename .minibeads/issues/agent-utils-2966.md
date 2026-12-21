---
title: 'release-key-custody: decide who can sign a runner release, before anything signs one'
status: open
priority: 0
issue_type: task
labels:
- deployment
- security
- runner-upgrade
created_at: 2026-12-20T06:09:22+00:00
updated_at: 2026-12-20T06:09:22+00:00
---

# Description

[galaxy-preview] This is slice 0 of #3102 runner-self-upgrade, and it's first for a simple reason: the dark core already verifies a signed manifest, a keyring with rotation and revocation, and a monotonic sequence, but nothing can use any of it until the operator says who holds the release key. Everything downstream inherits that answer, including whether a compromised build machine can sign code that runners will execute. No tooling should sign a real release, and no runner should pin a real key, before this decision is recorded.

The governing plan is [the runner self-upgrade survey](https://github.com/rrnewton/agent-utils/blob/07160fdfa57bfec4b2812fd8adb208c1d04aecaa/ai_docs/plans/2026-12-20-runner-self-upgrade.md#decisions-only-the-operator-can-make), with the dark crate beside it in [the same commit](https://github.com/rrnewton/agent-utils/commit/07160fdfa57bfec4b2812fd8adb208c1d04aecaa). That commit is the remote cherry-pick of local `452858d27828740fd39b0862f0cdb99d4040a0d2`; its crate, plan and #3102 runner-self-upgrade issue are byte-identical to the local original, and neither is on `origin/main` `53ea063749` yet. I checked the claims that matter here against the code rather than the plan alone: [`manifest.rs`](https://github.com/rrnewton/agent-utils/blob/07160fdfa57bfec4b2812fd8adb208c1d04aecaa/rs/runner-upgrade/src/manifest.rs#L294) defines a release keyring separate from any transport identity, judges revocation by name before the signature, and accepts any one active key, so a threshold really would be a different manifest. On main, a services snapshot still records no key, triple, version or sequence ([`snapshot.rs`](https://github.com/rrnewton/agent-utils/blob/53ea0637492452ed09cf655794d7224669727e0a/rs/agentctl/src/services/snapshot.rs#L620)).

The order for the whole set is #2966 release-key-custody, #3062 runner-release-tooling, #3095 runner-build-identity, #3096 between-runs-self-upgrade, #3097 merge-queue-self-upgrade, #3098 agentctl-self-upgrade, then #3099 runner-upgrade-blockers. Build identity can proceed beside tooling because it's useful alone, but nothing activates a signed release before this issue closes.

## Why this number

I surveyed below 3200 across 1,417 refs, their 763 distinct `.minibeads` trees, all reachable history, ref names, every commit body, 263 worktrees, the contents of 6,176 unique issue blobs, the current and plan trees, coordinator scratch prose and the plain-number reservations file. Only seven recent numbers appear nowhere: 2966, 3062 and 3095-3099. #3174 is reserved in prose, #3054 was left for a suggested audit, and the lower hard gaps are reservations, released names or reserved blocks, so I left them alone and assigned the seven clean numbers in slice order.

# Design

Four questions are inseparable here, because the keyring and the floor both assume their answers:

1. **Who holds the release key, and where?** Offline with the owner, on a build host, or in a dedicated signer service. A farm server identity must not become a release key in any version; the core already refuses that configuration, since a compromised channel shouldn't become code execution.
2. **One signer, or a threshold?** The keyring takes several active keys with any one sufficient. Requiring two signatures changes the manifest, and it's much cheaper to decide before anything signs.
3. **How do rotation and revocation travel?** A revocation can't arrive only over the channel it's revoking trust in, so the keyring itself should be a root-signed document with its own monotonic version, fetched from the release source and also carried inside each release. A runner that's been offline through a rotation still needs a stated path back rather than a permanent refusal nobody planned, and a runner that's simply offline can't learn a revocation at all. That last fact argues for an expiry on any delegated or operational key, with the clock risk that brings named rather than hidden.
4. **Who issues sequences?** The floor trusts the signer never to issue a sequence twice, never to go backwards, and to sign only successors. Two build machines issuing from local counters would break that quietly, so the ledger and its locking belong in this decision, not in whoever writes the first build script. One ledger per runner across all targets should reserve a number before signing and never reuse one a failed release burned, and a second producer running at once should lose by name.

My recommendation, as one option among the ones above: keep an offline, owner-held root that only authorises keyring rotations and revocations, and let a small dedicated signer — not a build host and not the farm server — hold the day-to-day operational key and the per-runner sequence ledger, signing only clean-archive descendants of main that carry gate evidence, with one operational signature sufficient for now. Offline-only signing is the safest option but makes every release a manual ceremony, while a build-host key is the easiest and means anyone who compromises a build machine can sign code the whole fleet will run; the dedicated signer costs one more service to run and protect, and in return build hosts stay untrusted, sequences have exactly one issuer, and the offline root can revoke the signer without asking the signer for help. The credible cheaper alternative is a delegated key on the build machine under the same offline root, which avoids running a signer and accepts that a compromised builder can sign until a revocation reaches every runner; a hardware token left on that builder doesn't close the gap, because it prevents key theft and not misuse — the compromised builder can still ask it to sign. Either answer can work, and this issue is where the operator picks one rather than tooling picking by default. A threshold can come later only if the operator accepts a manifest change then, which is exactly why that part wants an explicit yes or no now.

The remaining operator decisions in the plan aren't lost, and they don't all belong here. Retention, channels, cadence, halt authority and who drives an upgrade sit in #3062 runner-release-tooling, because dark staging can be built while they're open and activation can't. What health means sits with each adapter in #3096 between-runs-self-upgrade, #3097 merge-queue-self-upgrade and #3098 agentctl-self-upgrade. Farm fleet activation and the Python runners sit in #3099 runner-upgrade-blockers.

# Acceptance Criteria

- [ ] The operator's decision is recorded in the plan, naming where the root and any operational key live, who or what may use them, and what a compromised build host, source, signer and farm server can each still do.
- [ ] One signer or a threshold is decided explicitly. If it's a threshold, this issue carries the manifest change before #3062 runner-release-tooling signs anything; if it isn't, the record says what would make us revisit it.
- [ ] Rotation, revocation and the offline-through-a-rotation path are written down end to end, including the root-signed keyring's monotonic version, any operational key's expiry and clock risk, and how a runner learns a revocation when its source is the thing lying to it. Rotation and revocation run as drills on throwaway keys, and a revoked key's valid signature refuses.
- [ ] Sequence assignment has exactly one issuer per runner, with the ledger's durability and locking stated, and a restored or rewound ledger refuses rather than reissuing.
- [ ] Key generation, backup, loss and succession have a written procedure that a person can follow without the original author, and no private key or recovery material lands in this repository.

# Notes

Nothing here authorises generating a production key on a shared host just to unblock development. Tests and dark staging can use throwaway keys that are named as such, and a runner must never pin one.

A parallel filing of this program assigned these same numbers to farm-first slices, and this set folds its better detail in rather than letting two assignments stand. The assignments here are the canonical ones — #2966 release-key-custody, #3062 runner-release-tooling, #3095 runner-build-identity, #3096 between-runs-self-upgrade, #3097 merge-queue-self-upgrade, #3098 agentctl-self-upgrade, #3099 runner-upgrade-blockers — so the plan and #3102 runner-self-upgrade need their slice tables updated to these numbers before the dark core lands. Blockers sit in front matter where they're real: #3095 runner-build-identity has none because it can run beside the key decision, and #3099 runner-upgrade-blockers has none because its singleton lock, quiesce and census sections are worth doing on their own merits.
