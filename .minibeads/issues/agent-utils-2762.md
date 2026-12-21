---
title: 'validate-skills-select-package-contract: a change under skills/ selects no check, though the package-contract check can go red for it'
status: closed
priority: 2
issue_type: bug
assignee: unassigned
labels:
- validate
- selection
created_at: 2026-12-04T00:14:00-05:00
updated_at: 2026-12-20T16:00:00-08:00
closed_at: 2026-12-20T16:00:00-08:00
---

# Description

validate's path routing in `scripts/validate.py` classifies `skills/` as prose that "nothing can go red for", with an empty group set. Only the skill directories that a component lists in `validation/components.json` select that component.

So a change to another skill, plus its issue file, selects no check at all. A lane gating such a change either skips the package-contract check (`python.repository-infrastructure.package-contract`), which public skills must pass, or falls back to `--all`. The case was seen on 2026-12-03.

Gates are not exposed today: gate preflight runs package-contract on every gate. Local and path-selected validate runs are exposed.

# Design

- First confirm the gap: `validate.py --base <main> --list` on a skill-only change shows no package-contract step.
- Then route `skills/**`, and any other packaged prose the package contract reads, to the package-contract step, through the selection rules or `validation/components.json`.
- Keep the fail-closed inventory tests passing.

# Acceptance Criteria

- `--list` on a change under an unowned skill directory selects the package-contract step, shown by a selection test.
- The owned skill directories still select their components as today.
- If the gap turns out not to be real, Notes say why and the issue closes with that evidence.

# Notes

Reserved by coordb for this slug; the number is from coordb. Filed 2026-12-04 by cl-flaketriage in the reserved-number batch. Unstaffed. Related: #2753.

## Resolution

[galaxy-preview mu-debloat] The gap isn't real, and mu-shadow's cold review
caught me routing it anyway, so the routing is reverted and this issue
closes with the evidence the acceptance criteria allowed.

Only `skills/agentctl/SKILL.md` reaches a package. The embed script links
it into both agentctl editions, the Python checker lists it as a declared
resource, and a dedicated `skills/agentctl/` rule already selected the docs
lane for it. The other skills appear nowhere in the package checkers, whose
document lists come from `common/docs/` and the package trees. A Python
helper under a skill already selects the Python lane, whose label includes
package-contract.

Hygiene's repository-wide name scan reads every skill's prose, and one
Rust test reads `skills/agentctl-chat/SKILL.md` at runtime. That file now
names `rust.agentctl.test` exactly, which is the causal version of the
coverage this issue wanted. Adding package-contract to every skill
would make a local plan run a check the change can't affect, then make the
gate run that same check twice, so selection stays causal instead.
