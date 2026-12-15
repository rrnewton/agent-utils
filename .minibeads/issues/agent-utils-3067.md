---
title: 'kache-store-identity: one store, one daemon, and no silent default store'
status: open
priority: 2
issue_type: bug
created_at: 2026-12-14T22:07:17+00:00
updated_at: 2026-12-14T22:07:17+00:00
---

# Description

[spacecraft-preview] Slot builds are supposed to use one shared kache
store: code exports `KACHE_CACHE_DIR`, `KACHE_CONFIG`, and
`KACHE_RUNTIME_DIR` from `kache_store`, with
`KACHE_RUSTC_PATH_NORMALIZE=0`, only while the daemon unit is active, and
says the default store is never used silently
(`rs/wrkslotsd/src/config_docs.rs`, `py/wrkslots/cli.py`). #3065
passive-worker-tiers section 1 records the measured storage tiers and
this drift for a passive worker; this issue is the checkable guard and
retirement, which are not passive-worker work. Measured reality on one
box: two stores and two `kache-engine daemon` processes (the sanctioned
unit plus an older in-scope daemon), roughly 207 GiB registered against
two 100 GiB budgets with an inferred 110% GC trigger (#3065
passive-worker-tiers: no sweep ever fired between a budget and 1.102x
it) and 0 evicted, and a shell
carrying `RUSTC_WRAPPER=kache` with normalize off but no
`KACHE_CACHE_DIR` — wrapping rustc into kache's default store under the
home cache. The guard covers slot-env construction, not inherited shells,
stale daemons, or a second store's lifetime.

# Design

Make identity explicit and checkable: a doctor/status line naming store,
daemon unit and pid, budget, registered and evicted bytes, and refusing
or loudly naming a wrapper without `KACHE_CACHE_DIR`, a daemon not owning
the configured store, and a second daemon; retire the orphan store and
transient daemon only after identifying their writers (persistent owned
unit or none); name the storage tier each of shared store, slot targets
(same filesystem, reflink), home, and disposable temp belongs to. Sharing
stays honestly weak until measured: normalize off means path-sensitive
keys (new target 1/78 hits, exact-path clean rebuild 78/78; 48 h traffic
n=27, 1 hit), so a normalize-on experiment on one pair of projects
precedes any cross-project or farm-container claim.

# Acceptance Criteria

- One store and one daemon after retirement, proven by the status line.
- Wrapper-without-store and second-daemon cases covered by tests.
- GC eviction observed or the budget corrected, trigger included.
- No kache in farm v1.

# Notes

## Progress

[spacecraft-preview] 2026-12-14, first slice (wrkslots 0.12.0): the Python
full doctor kache section and identity/second-daemon/default-store/
wrapper-without-store findings, fixture-tested; kache never invoked.
Remaining, in order: P1 writer attribution and P2 GC trigger from source,
budget/registered/GC in the section, the build-path refusal (owner
decision on unverifiable identity), the Rust doctor half (Rust full-doctor
parity is not exact today -- it also lacks proof-mirror, shared-submodule,
worktree-config, and Eden findings -- so this was not silently diverged
from), and ops retirement of the orphan after quiescence. Issue stays open.
