---
title: 'runner-release-tooling: build, sign and stage a release nobody activates'
status: open
priority: 1
issue_type: feature
labels:
- deployment
- runner-upgrade
depends_on:
  agent-utils-2966: blocks
created_at: 2026-12-20T06:09:22+00:00
updated_at: 2026-12-20T06:09:22+00:00
---

# Description

[galaxy-preview] This is slice 1 of #3102 runner-self-upgrade, after #2966 release-key-custody. The dark core can verify a signed manifest and stage files into an immutable version directory, but nothing produces a release and nothing fetches one: the crate deliberately ships no network fetcher, and no deployed binary on main knows its own target triple at runtime. This slice makes staging boring while it still can't hurt anyone, because a release that never activates is the cheapest place to learn that the trust path is wrong.

The plan's [build order](https://github.com/rrnewton/agent-utils/blob/07160fdfa57bfec4b2812fd8adb208c1d04aecaa/ai_docs/plans/2026-12-20-runner-self-upgrade.md#the-order-id-build-the-rest-in) puts this before any adapter, and its [transaction](https://github.com/rrnewton/agent-utils/blob/07160fdfa57bfec4b2812fd8adb208c1d04aecaa/ai_docs/plans/2026-12-20-runner-self-upgrade.md#the-transaction) section is the contract: signature and all local policy pass before a file is fetched, and nothing the source sent executes — no version probe, no plugin check — until every digest has. I checked the code on both sides. The core's [`source.rs`](https://github.com/rrnewton/agent-utils/blob/07160fdfa57bfec4b2812fd8adb208c1d04aecaa/rs/runner-upgrade/src/source.rs) requires a peer authenticated against a pin and notes that a challenge doesn't bind the channel, so a network transport still owes SSH, TLS or something with the same job. On main, services snapshots already stage, seal and prove reuse by rehashing ([`snapshot.rs`](https://github.com/rrnewton/agent-utils/blob/53ea0637492452ed09cf655794d7224669727e0a/rs/agentctl/src/services/snapshot.rs#L152)), but the builder asks a locally compiled binary for its commit, which is a habit this slice must not copy for bytes that arrived over a channel.

## Why this number

The seven numbers for this set came from one survey below 3200 across 1,417 refs, all reachable history, 263 worktrees, commit bodies, issue contents and coordinator reservations; #2966 release-key-custody records the method. Only 2966, 3062 and 3095-3099 appeared nowhere.

# Design

1. Release tooling builds per target from a clean archive of a named commit, and it signs the manifest through the one canonical-encoding function the verifier uses. A second implementation of that encoding is a disagreement waiting for a release night, so tooling shares the library rather than restating it.
2. Artifacts publish into a content-addressed store, and publishing is idempotent: the same release again changes nothing, while different bytes under a taken sequence refuse by name. The farm's cache and the launcher's hash-named snapshots both show the shape; this slice should reuse a shape rather than invent a third one, and say plainly where the store lives and what proves an object is the one the manifest named.
3. The source needs an operator choice, and the recommendation is static HTTPS files — a signed manifest beside content-addressed blobs — mirrored into the farm's blob store as a cache and never as the root. A worker that can only upgrade through the farm is locked out precisely when a wire mismatch or a farm outage is why it needs to, and binaries in a Git release bloat every clone and put a repository credential on every runner. The transport key stays distinct from the release key either way, since TLS or a pinned peer says which server answered and only the manifest signature says these bytes are a release. One awkward fact belongs in the open: the core's source abstraction demands a peer that signed a fresh challenge, and static files can't do that, so either the operator runs a small challenge endpoint or the core learns to fetch signed bytes under tight size caps without a peer proof. An unauthenticated source could still waste disk, learn which runners exist, and hold an old signed manifest in front of a runner that would otherwise move on.
4. A runner-side staging command, or a library entry point a test can drive, stages and verifies a release it never activates. Refusals name their reason and leave no version directory a later run could mistake for proved.
5. Stage, activate and retain become separate verbs over the same journal before any adapter bakes in the core's one-call transaction. A farm wants every machine to stage and verify a release days before a short cutover, an operator wants to halt between those moments, and a busy runner wants to keep its candidate. Stage never touches the pointer, the floor or a running process, so even a refused runner can stage when the operator says so; activate re-proves a staged candidate against current policy, because floor, revocations and wire can all have moved since staging; retain keeps one previous proved version by default and never deletes a directory the pointer, the journal or a running process still names. This slice builds and tests the split, and #3096 between-runs-self-upgrade is where activation first runs for real.
6. Enrollment is where trust arrives, and nothing yet provides it. A runner records its name, its store, the source and its transport pin, the release keyring and its channel, and it initializes the store from the build identity of what's actually running. There is no trust-on-first-use: the keyring arrives in a bundle the operator delivers with the install, or signed by the root key, and a runner with no enrollment refuses every upgrade verb by name. Machine registration for the farm is a different ceremony with different keys — it says which data may travel to a box, not which code may run there. Re-enrolling a runner whose store was lost must not quietly reset its floor to nothing; an unknown floor needs an operator to state one.
7. The dark crate's own tests finally run here if they haven't already. Nothing compiled it in its first slice, so the first build, clippy pass and test run are prerequisites, not assumptions this issue inherits. Landing that crate dark becomes the safer choice once it passes, since an uncompiled workspace member can break every build on main while a proved one drifts on a branch.

Three operator decisions belong with this slice because activation needs them and dark staging doesn't: retention past the health gate (delete the old version, or keep one and decide who may lower a floor and how that's recorded), channels and cadence (does every runner track main, how long does a release soak on one machine, and who can halt a rollout), and who drives an upgrade (the runner itself, or a small stable supervisor that upgrades rarely). The plan prefers the supervisor, since a new binary recovering its own bad transaction is supported by the journal and still not something to lean on. This issue can build staging before those answers land, but it shouldn't close without recording them or naming the issue that owns each one.

# Acceptance Criteria

- [ ] The dark core compiles, passes clippy with warnings denied, and its causal tests run green — or the reds are fixed here, since nothing downstream should build on an unrun crate.
- [ ] Tooling produces a signed release for at least one runner and target from a clean archive, with the commit, triple, version, sequence, exact wire where one exists, state schema and every file's digest, size and executable bit in the manifest.
- [ ] A staging run verifies and stages that release without activating it, executing nothing the source sent, and a tampered file, rewritten manifest, revoked key, wrong triple, stale sequence and unauthenticated source each refuse by name with the supervisor's event list still empty.
- [ ] Re-staging a version that already stands proves and reuses it or refuses it; it never writes into it. A transfer that outgrows its signed size stops there rather than filling a disk first.
- [ ] Stage, activate and retain run as separate commands and library calls. Staging alone leaves the pointer, the floor and the supervisor's event list untouched, a superseded candidate is collectable, and a crash between verbs leaves a staged candidate beside an untouched current version.
- [ ] An unenrolled runner refuses all three verbs, enrollment from an unsigned or wrong-runner bundle refuses, and re-enrollment without a stated floor refuses too.
- [ ] Publishing the same release twice changes nothing, and different bytes under a taken sequence refuse by name. The source choice is recorded, including the challenge-endpoint-versus-signed-bytes question.
- [ ] Retention, channels and halt authority, and self-driven versus supervisor-driven upgrade are recorded as operator decisions, with the consequences the plan names.
- [ ] No live runner changes behaviour, no standing process is touched, and no production key appears in tests, fixtures or this repository.

# Notes

Dependencies run #2966 release-key-custody, then this issue, then #3096 between-runs-self-upgrade. #3095 runner-build-identity can proceed in parallel, since identity is useful even if signing policy takes a while to settle. Reproducible builds would strengthen any delegated key's story a lot — a second machine getting the same bytes is evidence the builder didn't slip anything in — but they're a campaign of their own and shouldn't gate this slice.
