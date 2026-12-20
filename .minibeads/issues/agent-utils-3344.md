---
title: 'output-removal-gate: uncollected state refuses teardown in both editions'
status: open
priority: 1
issue_type: feature
labels:
- wrkslots
created_at: 2026-12-20T05:37:23.609792468+00:00
updated_at: 2026-12-20T09:26:09+00:00
---

# Description

[galaxy-preview ephemeral030] #3341 made outputs declarable and collectable, and nothing stops a caller from removing a slot that never collected them. This slice closes that.

Finish should collect declared outputs first and record them in the handoff as collected, while undeclared ignored files keep refusing. That interaction is the real work, since a declared output in a checkout will almost always be an ignored file, and today finish refuses it, archives it locally, or records it as discarded, none of which is right for a file that's already in a durable store. Remove, retire-pending, and ttl-teardown then refuse undeclared, uncollected, changed, and stale-generation state by name. Both editions, because finish and remove route to Rust in the soak while slot-blockers and ttl-teardown stay in Python. The plugin also moves from an explicit argument into host configuration here, and host-specific values belong in the untracked local override, which accepts a fixed set of keys.

## Progress

[galaxy-preview ephemeral2] The gate landed in wrkslots 0.21.0, and this issue stays open for the plugin's host-configuration clause and the undeclared-slot decision. Two sentences in the description above didn't survive contact with the code, so I'm correcting them rather than leaving them to be read as delivered.

Finish doesn't collect. It's owner-authenticated and the store plugin holds the credential, so collecting there would put that credential in the agent's ancestry, and the plan's lifecycle order had said collect, then handoff all along. The coordinator collects, finish rehashes the declaration and receipt under the locks before any archive side effect, and it records the verified result as `collected_outputs` in the handoff. Uncollected, changed, vanished, grown, invalid, or missing-receipt state refuses by kind and detail even under `--archive-ignored` or `--discard-ignored`. Collection replaces the ignored tar only for exact path, size, and hash triples, which is what keeps an undeclared sibling in a collapsed ignored directory refusing, archiving, or discarding, while a collected output that's untracked rather than ignored still refuses finish as dirt.

Removal reads the declaration and receipt itself before salvage and again before the fence, and Rust makes the second check under the locks before its first event. The salvage receipt journals the collected triples, so the fenced recheck still works at the moved path. `slot-blockers` carries the same kinds, and `retire-pending`, the removal batch probe, `ttl-teardown`, and recycle admission honour the gate in the editions that have each command, with one refusal body and each edition's older exit code and prefix. The handoff field is schema level 4, so `writer_ceiling: 3` refuses a declared finish and a removal whose receipt would carry triples, and an older reader refuses to act on a slot carrying it.

What remains, precisely:

- The plugin still comes from an explicit `outputs collect` argument. Pinning it in host configuration means the untracked local override, which accepts a fixed set of keys, and that work hasn't been done. A receipt is therefore only as trustworthy as whoever collected it.
- Undeclared state doesn't refuse teardown, although the description asked for it. The gate covers an agent slot that declared outputs for its current generation, `--none` included, because stranding every slot that never opted in wasn't this slice. `outputs check` still calls an undeclared slot not ready and a warm request refuses it, and validate slots aren't gated. Closing the gap is a migration with a date attached, so it wants a decision rather than a stricter reading of the landed code.

Two edges are named in the guide rather than hidden. A declared output inside an initialized submodule isn't partitioned out of that submodule's ignored set, and Eden's own dirty rules can still refuse a collected checkout output. No real store, slot, or teardown has been touched. The evidence is disposable registries with a fixture plugin, including a real finish, a changed-output refusal with the slot intact, recollection, real removal in both editions, and a Python-finished slot removed through Rust, so latency, credential expiry, and a real store ceiling stay unmeasured.
