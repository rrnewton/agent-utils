---
title: 'quoted-dialog-form: a captured dialog printed by a tool, and a Codex reply that says an approval phrase, are not a blocked pane'
status: open
priority: 2
issue_type: bug
labels:
- agentctl
created_at: 2026-12-29T06:55:00+00:00
updated_at: 2026-12-29T06:55:00+00:00
---

# Description

Follow-up to #3474 false-approval-prompt, which stops reply prose and a tool result's changed-files rows from reading as an approval prompt on a Muse or Claude Code pane by reading the drawn input box instead of the words. Two shapes it deliberately leaves, each still a way for a pane that only quoted a decision to be refused every typed delivery, and through its queue every restart:

1. **A whole Claude Code dialog printed by a tool.** A pane that ran a plain `cat` of a captured permission dialog, option rows included, reads as a blocking question through the loose form recogniser behind `screen_blocks_typing` (`ClaudeTui::classify`). That recogniser scans the whole screen for `Do you want to proceed?`, then for numbered `Yes`/`No` option rows after it and a `Bash command`, `dangerous` or `requires confirmation` context row above it, with no regard for where on the screen they stand. Probed on a working pane whose tool result printed the captured dialog under the spinner and a drawn input box: the phrase scan says no decision, `classify` says BlockingQuestion, and the typing gate refuses. The strict recogniser (`permission_denial`) and the auto-mode and folder-trust recognisers already read only the form under the screen's last solid rule; the loose one should read the same region. The generic menu detector behind an unknown harness has the same reading through its numbered-menu leg: the same unprefixed dialog above an idle input box still opens `menu_open` (`❯ 1. Yes`), so an unknown pane that printed it is blocked too; #3474 left that leg as it was on purpose, and this issue is not done until both readers are scoped. The care is that the same classifier answers `agentctl prompts` and `agentctl answer`, and a picker or slash menu drawn below a drawn box is a real state it must keep.
2. **Codex reply prose.** Codex draws no ruled input box and puts a banner directly above its composer, so a drawn composer proves no dialog is absent and the phrase scan stays whole there: a Codex reply that says an approval phrase in its bottom twelve rows still reads as a prompt. A fix needs the shape of Codex's own dialog (its question, its numbered options, its hint line) or of its banner, not a rule borrowed from the other two harnesses, and the existing herdr compatibility tests that keep the banner above `»` blocking must stay.

The reproduction screens for both are in the tests of #3474 (`rs/agentctl/src/agent_watch/tests/prose_is_not_a_prompt.rs`), which cover the prefixed changed-files form and leave these two out.

# Acceptance Criteria

- [ ] A Claude Code idle or working pane whose tool result printed a whole captured dialog (permission dialog, folder trust, hook confirmation), with its option rows and context row unprefixed, is no decision for `screen_blocks_typing`, `blocked_finding`, `blocked_finding_for`, the watcher pass and, for an unknown pane, `menu_open`, with a drain typing into it.
- [ ] Every real Claude Code dialog, picker and slash menu still blocks or classifies as before, including a picker or menu drawn below a drawn input box, and `agentctl prompts` and `answer` read the same forms they read today.
- [ ] A Codex pane whose last reply says any phrase of the approval table is no decision, while Codex's own dialog and its banner above the composer still block.
- [ ] The tests loop over the approval table, show each new check red by turning it off, and the support matrix and changelog say what each harness gets.
