---
title: 'farmd-skill-discoverability: a farm skill points operators to the landed docs and CLI'
status: open
priority: 2
issue_type: feature
labels:
- farmd
created_at: 2026-12-16T18:10:00Z
updated_at: 2026-12-16T18:10:00Z
---

# Description

F2 from a controlled-build friction review, rated 4. That record isn't in
this tree, so this issue carries the finding in full.

An old checkout can lack farmd docs entirely, and no installed skill names the current quickstart, userguide, or submit help.

# Acceptance Criteria

- A `farmd` skill in the catalogue in `skills/README.md` starts from the installed binary (`--version`, `quickstart`, `userguide`, `help submit`, `help collect`) and names the landed docs, so an old checkout can't be read as the deployed service.
- `agent-utils-setup` offers the skill to a project that uses a farm, one link like every other chosen tool.
- The skill keeps tokens, profiles, images, and vetoes with the operator, and it scopes a one-attempt submit to a controlled proof rather than ordinary work.
- This stays open until a harness actually links the skill; a catalogue line alone isn't discoverability.
