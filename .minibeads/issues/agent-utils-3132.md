---
title: 'slot-type-launch: wrkslots infers and carries the slot type, and agentctl refuses a validate lane by name'
status: open
priority: 2
issue_type: bug
labels:
- agentctl
- wrkslots
- eden
created_at: 2026-12-20T05:38:00Z
updated_at: 2026-12-20T05:38:00Z
---

# Description

[galaxy mu-condor] A coordinator who starts a lane in a validate slot meets a mismatch nobody asked for. Agentctl never sends `--slot-type`, in either edition, and wrkslots `shell-command` defaults an omitted type to `agent`, so #3195 agentctl-eden-slot-launch's new check refuses every validate slot with "is a validate slot, not agent" — as though the caller had claimed otherwise. Git and Eden slots fail alike, and so does every other launcher. The refusal is early, which is good, but it doesn't say whether a validate lane is supported, and it doesn't name a route that stands.

The number is surveyed rather than guessed. The fresh survey of 2026-12-20 covered every ref tip, the reflog, the archive, every worktree, the stash, issue history and commit bodies, and #3132 was free and unmentioned below 3200. Several nearer numbers weren't: #3188, #3191 and #3192 are taken in flight, and #3174 is reserved in prose.

## What the code says

Slot names don't leave anything to guess. Appending a record refuses a name the active registry already holds whatever its type, and `_find_record` finds the one record a name names, so an omitted `--slot-type` can take that record's own type. An explicit type should still have to match, because a caller that means one type shouldn't quietly get the other.

The lifecycle, not the launch, decides whether a validate lane can be supported. Boxing a validate checkout is the easy half, and wrkslots already does it. A lane bound to one couldn't finish, though:

- Validate slots can't carry an agent handoff (`write-handoff` and `release` refuse the type), while `slot-blockers` mirrors the agent removal rules and reports `no-handoff` whenever none stands. A plain `agentctl stop` would therefore refuse for good, and the removal it guards asks for agent preconditions rather than `--validate-complete` and a terminal run record.
- Removal skips salvage for a validate slot because the checkout is a throwaway run checkout. Work a lane authored there would go with it.
- `recycle` is agent-only by its own words, since a validation row exists to be removed, so replacing a lane in place can't stand either.
- One agent holds at most one agent slot, while validate rows are deliberately outside that rule, so the ownership accounting a lane relies on doesn't cover them.

Supporting the bind would mean redefining what a validate slot is. Agentctl should refuse it by name instead, and point at the two routes that do stand: a fresh agent slot for a lane, or `wrkslots run SLOT --slot-type validate --cwd <checkout> -- COMMAND` for a command in that checkout.

## Scope

- Wrkslots, both editions: `shell-command` takes the record's type when `--slot-type` is omitted, still refuses a named mismatch in either direction, and carries the held type in the JSON reply (`slot_type`) and in the printed `run` line. A coordinator box carries no type and refuses the option. Python `run` infers the same way through `slot_view`, since `run` is the supported route into a validate checkout; the printed line names the Python entry and the Rust CLI refuses `run` by name, so that's the whole of `run` in both editions. The image verbs keep their agent default, because they address storage by type and name rather than asking a record.
- Agentctl, both editions: the launch call still names no type, and the call itself judges what wrkslots carried. A validate slot refuses there, before any record, tab or pane, which covers start, the root relay line, revive and restart, plus the Rust write-sandbox and coercion routes. Both editions say it in the same words, and the run route names the checkout itself rather than an alias, which exists only inside the box that binds it.
- The owner bind refuses a validate status row in both editions, as defence in depth. A record written by hand or by an older pairing can still name one, and that row is the one the start bind, `rebind-slot` and restore's transfer already read.
- No record field. A slot's type can't change while the slot stands, archived names aren't reused, and only agent slots can be bound, so an agentctl record naming a slot already names an agent slot. Adding `slot_type` to the record and launch spec would buy skew across editions and say nothing new. Revive asks wrkslots again, and that's where a stale record meets the truth.
- Pairings keep working. The #3195 landing check runs first, so a manager that names no landing directory still meets that refusal whatever type it claims. A manager that names a landing directory but no type is the #3195-era pairing, whose omitted `--slot-type` defaulted to agent and refused a mismatch, so a reply that stands proves an agent slot. Requiring the field would break a pairing that works today, and a type wrkslots doesn't hold is a bad reply rather than a launch.

Out of scope: making `slot-blockers` validate-aware, teaching stop or replace about validate slots, and any live Eden lane. The trial still needs its own probe, and #3195 owns that.

## Validation

Focused tests only, hermetic throughout, with Git and Eden covered in each tool. The wrkslots differential proves inference and carriage for agent and validate slots of both kinds, an explicit held type answering identically, a validate Eden alias, and every mismatch refusal matching between editions, beside the Python `run` view. Agentctl tests prove the named refusal on start for a Git slot and for Eden under cgroup, an alias, root and a write-sandbox launch, with nothing created; the #3195-era and pre-#3195 pairings; an unknown type; a revive refusal; and a bind that moves nothing.
