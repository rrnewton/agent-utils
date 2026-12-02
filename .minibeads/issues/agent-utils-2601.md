---
title: 'buck-deps-unpopulated-tree-skip: consumer-side hook change so a slot with no populated primary tree skips the dependency generator instead of failing it'
status: closed
priority: 2
issue_type: bug
assignee: mu-wshooks
labels:
- wrkslots
created_at: 2026-11-30T17:05:00-05:00
updated_at: 2026-12-01T22:28:31-05:00
closed_at: 2026-12-01T22:28:31-05:00
---

# Description

This is a consumer-side report-back issue. No wrkslots code changes under it.

A consumer configures four post-provision hooks. The fourth runs a Buck dependency generator inside what it expects to be a primary tree, and is meant to skip when the slot holds no primary tree at all. In a slot that holds only the sibling tree (the superproject checked out with that tree populated and the primary submodule not populated), the hook fails the whole create instead of skipping.

The skip test in that hook checks that several primary-tree names are all absent from the checkout. The primary submodule's directory exists in the superproject even when the submodule is not populated, so the absence test does not fire, no generator is found, and the hook exits non-zero with its "no supported generator" line.

This failure shape is an inference from reading the hook's shell and the submodule layout. It was not reproduced by running the consumer's hook, and it is marked as such wherever it is reported back.

# Design

Consumer-side only:

- Base the hook's skip on a populated primary tree, not on the submodule directory being absent: skip when there is no executable generator in the primary tree and the primary tree is not checked out (for example, no git marker at its root), with the same one-line skip message shape as the hook's other skips.
- Keep failing, as today, a checkout whose primary tree IS populated but whose generator is missing or fails; that case is a broken tree, not a tree-less slot.
- Update the consumer's hook tests: the populated-but-generator-missing fixture still fails, and a new fixture whose primary directory exists but is unpopulated skips.

Deliberately not done in wrkslots: per-checkout-name hook scoping. Hooks already scope by slot type. A new scoping field in the configuration is a new persisted/config shape that an old pinned reader refuses outright, so the reader-skew cost is not worth paying for a check the hook can make itself from the checkout it runs in.

# Acceptance Criteria

- The report back to the consumer names the hook, the absence-test flaw, and the populated-tree test to use instead, with the inference marked as not run.
- The consumer's hook, once changed on their side, skips a slot whose primary directory exists but is unpopulated, with one skip line.
- A populated primary tree with no generator, or a failing generator, still fails that hook on the consumer's side.
- No wrkslots source, configuration field, journal field or event kind changes under this issue; an old pinned reader is unaffected by construction.

# Notes

Number allocated by the lead coordinator on 2026-11-30, from a consumer report through its coordinator the same day. wrkslots runs configured post-provision hooks verbatim in each new checkout and already offers slot-type scoping for them; nothing in that mechanism assumes any particular tree layout. The fix lands in the consumer's configuration and its hook tests, at their next pin bump at the earliest.

## Resolution

Closed as report-back / no agent-utils code change, per STEP 0 ownership finding and coordinator approval. The fourth hook is consumer-owned; the report says hooks are scoped only by slot_type and deliberately does not add per-checkout-name scoping because that would introduce a config field an old pinned reader refuses. The consumer-side fix is to skip when the primary tree is unpopulated rather than relying on absence. The failure mode remains an inference from reading the hook shell and layout, not a reproduction. Coordinator owns the consumer communication and any source change on their side.
