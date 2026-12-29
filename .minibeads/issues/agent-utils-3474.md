---
title: 'false-approval-prompt: reply prose and quoted rows are not an approval prompt, so a pane that says "approval required" stays reachable'
status: open
priority: 1
issue_type: bug
assignee: cl-hosted
labels:
- agentctl
created_at: 2026-12-29T05:25:00+00:00
updated_at: 2026-12-29T05:25:00+00:00
---

# Description

`approval_prompt_line` treats a row as an approval prompt when it holds any phrase of the union of every harness's list and sits in the bottom twelve screen rows. It never asks whether that row is a dialog. A Muse lane ended a turn on a reply row that said "with design approval required before code", eleven rows above its drawn idle editor, and every typed path refused it as a blocked pane: ordinary drain, working follow-up, `send --urgent`, the discarding interrupt and the readiness signature all read the one detector. Restart needs an empty queue, so the queue could not drain and the pane could not restart. Nothing short of typing into the pane cleared it; it cleared when a monitor woke the agent and a new turn pushed the row out of the window, eleven minutes later, with a coordinator unreachable and a worker's design wait held.

The same match fires on rows that are neither the agent's reply nor a dialog. A working Claude Code pane was flagged because a Bash result drew a changed-files view of a file another process was writing, and one row of it was a dialog question. The watcher and quick check then report an approval-prompt episode, urgent sends refuse, and the readiness signature says `working:decision`. Any agent that reads, greps or reviews agentctl's own sources and fixtures, or sits where another process writes them, can trip it.

A real dialog takes the harness's input box's place: Muse's command form and peer dialog stand where its editor would, and Claude Code's permission dialog, picker and trust screen stand where its box would. So a screen that draws the box has no dialog standing where the box would, and any phrase in or above it is a draft or transcript. The fix reads that proof instead of the words: for a Muse, Claude Code, unknown or unnamed pane, a verified Muse editor or a framed Claude Code input box (two rules around a prompt row that is not a numbered option) means no phrase counts in or above the box. The rows below it, the footer or anything drawn after the box, are still read, so a prompt there still blocks; the one exception is Muse's known terminals panel under its editor, whose rows are text the agent wrote (a sub-agent's objective, a monitor's description) and which can never be a dialog. Codex draws no ruled box and puts a banner directly above its composer, so it has no such proof and keeps the phrase scan.

# Acceptance Criteria

- [ ] A Muse idle screen whose last reply row carries any phrase of the union, above the drawn editor with and without the terminals panel, is no decision for every reader: `approval_prompt_line`, `screen_blocks_typing`, `blocked_finding`, and the watcher pass reports no approval-prompt episode.
- [ ] A Muse screen whose terminals panel rows carry any phrase of the union, and a Claude Code idle or working screen whose reply prose, or whose tool result's changed-files view of a whole file (every row numbered and marked `+`), carry any phrase of the union above the input box, are no decision for the same readers; a labelled top border counts as the box.
- [ ] The tests loop over the union table, so a phrase added later is covered without a new test.
- [ ] The generic menu detector behind an unknown harness (its status, its typing and Enter guards, the watcher's approval episode) reads the same proof: prose, a quoted file or a panel row above or in a drawn Muse or Claude Code box is no menu, with the numbered-menu and yes/no readings unchanged, and a phrase below the box still is.
- [ ] Claude Code's folder-trust screen is read only below a drawn input box, so a trust file quoted above an idle box holds no send or launch, while the real screen still does; the relay trust check reads its own harness's dialog; the auto-interrupt's dialog-hint guard reads the same window.
- [ ] A prompt drawn below a drawn input box still blocks, and so does a phrase in a row under Muse's editor that is not its terminals panel.
- [ ] Every dialog still blocks: Muse's command form and both peer fixtures, Claude Code's permission dialog and folder trust, a picker standing between two rules, and Codex's banner above its composer; a phrase in prose above a real form still reports the form.
- [ ] A queued prompt behind a prose-only Claude pane or Muse pane is delivered by the drain, idle and while working, so the queue empties and a restart is no longer held by it.
- [ ] The harness support matrix and the agentctl changelog say what each harness gets; Codex reply prose stays a named residual, with its reason.

# Notes

## Residuals this issue names and leaves

Both are a separate follow-up (wrkbox, 2026-12-29), outside this issue's acceptance: the acceptance above covers changed-files views, whose rows carry a line-number prefix, and reply prose; it does not cover a plain `cat` of a captured dialog. They are filed as #3502 quoted-dialog-form, which carries the probe evidence.

- **Codex reply prose.** Codex draws no ruled input box and puts a banner directly above its composer, so no drawn-composer proof exists and a Codex reply that says a phrase in its bottom twelve rows still reads as a prompt. A fix would need the banner's own shape.
- **A whole Claude Code dialog quoted by a tool result.** The loose form recogniser behind `screen_blocks_typing` (`ClaudeTui::classify`) scans the whole screen for `Do you want to proceed?` with its option rows and a `Bash command` context, so a pane that printed a captured permission dialog, option rows included, still reads as a blocking question (probed on a working pane that `cat` a captured dialog: the phrase scan says no decision, `classify` says BlockingQuestion). The strict recogniser already reads only the box under the last solid rule; the loose one should too. It is not folded in here because the same classifier answers `agentctl prompts` and `answer`, and a picker or slash menu below a drawn box is a real state it must keep.
