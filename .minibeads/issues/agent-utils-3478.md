---
title: 'eden-buck-out-clean: clean-caches reaches an Eden slot buck-out instead of reporting it BLOCKED and leaving the bytes'
status: closed
priority: 1
issue_type: bug
assignee: mu-condor
labels:
- wrkslots
created_at: 2026-12-28T08:16:00+00:00
updated_at: 2026-12-28T08:16:00+00:00
---

# Description

[galaxy-preview] #2973 buck-out-cache-root gave every slot a derived buck-out root, but `clean-caches` couldn't reclaim one from an Eden slot. Configured cache globs and the default checkout target are judged with Git, and cache selection never dispatched on the checkout's VCS, so Git ran in a Sapling backing and the whole slot reported BLOCKED. The derived root's removal would have left the mass anyway, since it reported buck-out bytes in a REMOVED row and deleted cargo alone.

The fix dispatches on VCS in cache selection, in audit in both editions, and in finish and import journals — a recycle journal can't carry Eden at all, because its validator refuses any non-Git checkout during provenance validation, so it isn't a third case. Nothing inside an Eden mount is walked, in its outside, in-slot or legacy form, and the derived root empties buck-out beside deleting cargo through the bound traversal that planned it. Links stay leaves however they resolve, mount crossings report during planning, the buck-out directory keeps its inode for the redirection that names it, and routed stores stay reported and uncleared (#3472 target-output-enforcement).

Two limits remain, and neither is this issue to settle. An outstanding `create-eden` journal still refuses cache cleanup and audit globally, before any slot filtering, which predates the fix and wants its own recovery-shaped answer. The gate scan still can't see a plain buck2 process, because a slot keeps its daemon and an idle daemon would block every later clean, so an operator names dead slots one at a time rather than running a blanket `--yes`.

Closed by the commit that carries this file. A dry run of the same code, backported to an older pin, admitted six real dead Eden slots and removed nothing; that wasn't this tip, so a fresh dry run at the landed head comes before any apply.
