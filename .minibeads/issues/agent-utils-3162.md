---
title: 'build-cache-admission: a new slot''s linked cache must fit above its own floor'
status: open
priority: 1
issue_type: feature
labels:
- wrkslots
- disk
created_at: 2026-12-17T17:27:29.498083841+00:00
updated_at: 2026-12-17T17:43:32.452129538+00:00
---

# Description

[galaxy-preview mu-diskattrib] The slot quota never covers a slot's linked build-cache root, and that root often lives on another filesystem, so the disk_* floors can't see the pressure that matters. A host can therefore keep admitting slots whose caches are what's actually filling the disk, with every floor reporting room to spare.

Commit 83993e1db7109b3a891823434c528a4a128d0beb on mu-cacheadmission/build-cache-admission (wrkslots 0.18.0) implements the admission check, and this issue gives that work its number; the commit itself notes that no issue was assigned to the lane, which is why the root changelog has no line yet. The branch is that one commit on top of the main it started from, and I haven't integrated, gated, or enabled it anywhere.

The optional build_cache_admission section carries new-step, pause, and hard-stop floors beside agent and validate reservations. The operator configures all of them together, and none of them names a host. Create admits a slot only when free space on the cache filesystem covers the new-step floor plus that slot type's whole reservation, with no override. Run meets the same check when it would create a missing cache root, so an old or imported slot can't start a brand-new cache below the floor. A slot whose root already exists is never gated, since cleanup and recovery have to keep working, and audit reports pause and hard-stop without signalling anything. Recycle and import aren't admitted themselves, and the guide names a recycle that keeps an existing root as the softer hole that leaves.

Nothing is reserved in aggregate, and the section makes the operator say so. It requires semantics: "marginal-only", because ten slots admitted while space looks plentiful each pass the same check and can still fill the filesystem together. A correct unspent-bytes ledger isn't feasible here: a cache base can be shared across projects, nothing proves another registry's unspent bytes, counting whole reservations against free space double-counts what's already spent, and walking every cache tree under the registry lock would make the check pay for what it's protecting. A filesystem quota remains the hard aggregate bound, and the commit doesn't itself sign off on enabling the section anywhere.

# Design

Keep admission a cheap marginal check against free space now, rather than a ledger wrkslots can't make truthful across registries. The configuration carries the operator's sign-off, so nobody can set budgets believing the tool reserves bytes in aggregate.

The smaller doors matter as much as the headline check, and 83993e1db7 closes them in both editions. ignorable_keys can't list the section, an unvalidated section refuses instead of defaulting a floor to zero, and setting the section requires a wrkslots version that understands it, so an older reader refuses instead of skipping the check. Rust create and audit load the configuration once, which means admission judges the file version whose SHA the locks gate on, and the Rust differential passes --machine so native create actually reaches admission. The guide names the unmounted-mount-point caveat and gives a coherent example, while the wrkslots skill describes the cache lines beside disk_*.

Enabling the section on a real host is a separate operator decision. It needs budgets chosen for that host's cache filesystem, plus a filesystem quota if a hard aggregate bound is wanted; this issue shouldn't quietly become that sign-off.

# Acceptance Criteria

- [ ] Integrate 83993e1db7109b3a891823434c528a4a128d0beb and run the gate its author couldn't: Rust compilation and clippy, the fixed differential, the fail-closed unit test, audit payload parity, the config-convert round trip, and the broad suites. The light evidence already on the commit covers the Python cache-roots file, yamlconfig, documented defaults, strict mypy on the touched production Python, rustfmt, config-documentation parity, and the client-name checker.
- [ ] Prove real cross-filesystem behaviour, since a cache root on another filesystem is the case the disk_* floors miss. A create refusal, a missing-root run refusal that leaves no root behind, equality admitting, and an existing root staying ungated at zero free each deserve a case.
- [ ] Add the root changelog line under this issue's number and slug when the change lands, and keep one slug across the issue, branch, and commit body.
- [ ] Decide host by host whether to enable build_cache_admission, with the operator's marginal-only sign-off in the configuration and budgets that fit that cache filesystem. Audit's pause and hard-stop lines should be visible to whoever watches the host before the floors start refusing work.
- [ ] Say plainly what remains unbounded after landing: recycle and import aren't admitted, an existing root is never gated, and only a filesystem quota bounds everyone's caches together.
