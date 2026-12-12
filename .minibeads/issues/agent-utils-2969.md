---
title: 'muse-trust-prompt-false-positive: transcript prose containing "workspace trust" blocks all delivery'
status: closed
priority: 0
issue_type: bug
labels:
- agentctl
created_at: 2026-12-09T11:10:00-08:00
updated_at: 2026-12-09T11:10:00-08:00
---

# Description

`muse_trust_prompt` (`rs/agentctl/src/client.rs`) classifies any
screen containing the bare substring `workspace trust` as Muse's
workspace-trust dialog. A working coordinator pane whose transcript
mentions the phrase as prose — a delivered review line about
workspace-trust reads, and the probe's own error line quoting the
refusal ("Muse workspace trust prompt requires human
attention...") — therefore classifies as a trust prompt on every
probe. Status reads `unknown`, and send/drain refuse with "no
input was submitted" while the pane shows a working session with
an empty composer and no trust dialog. The inbox backlog grows,
and watch notices quoting the probe error re-emit the phrase into
the transcript, so the block sustains itself while the phrase
stays in the read window.

The bare substring also sits in Muse's approval markers
(`rs/agentctl/src/harness/muse.rs`), where the same prose can read
as an approval wait.

The function's own comment states the intent — "Recognize only
explicit workspace-trust questions" — and the dialog it guards
is a question with selectable options ("Do you trust this
workspace?" with cursor-marked Yes/No rows), drawn before any
composer exists.

# Design

- `muse_trust_prompt` requires dialog evidence, not a phrase:
  an explicit trust question on one line ("trust this workspace",
  or "do you trust" naming a workspace or folder), a cursor-marked
  option row shortly below it, and no composer frame on screen.
  Turn markers above the question (quoted transcript text) veto
  the match, as the plugin-hooks dialog guard already does.
- The bare `workspace trust` substring is dropped from the
  classifier and from Muse's approval markers; approval phrases
  keep the explicit question forms.
- The plugin-hooks loose match (`muse_hooks_trust_prompt`) gets
  the same composer veto: scrollback prose quoting "Review plugin
  hooks" and "Continue without trusting" above a live composer
  no longer names the pane "waiting: hooks trust". The strict
  dialog matcher that answers the dialog is unchanged.
- Both editions carry the fix: the Python `muse_trust_prompt` and
  `muse_hooks_trust_prompt` mirror the Rust classifier and veto,
  so the editions classify the same screens the same way. The
  cross-edition differential fixture now draws the real dialog
  (question plus cursor option block) instead of a one-line
  phrase, which only the phrase matcher accepted.

# Acceptance Criteria

- Transcript prose containing "workspace trust" (a review line, a
  quoted probe-error line) does not classify as a trust prompt;
  delivery to that pane proceeds.
- The real dialog ("Do you trust this workspace?" with
  cursor-marked options, no composer) still classifies.
- A quoted question inside a transcript (composer present, or
  turn markers above) does not classify.
- A trust question with no option rows does not classify.
- Hooks-dialog words quoted above a live composer do not name
  the pane "waiting: hooks trust"; the real hooks dialog (no
  composer) still does.
- Approval-marker union test updated; existing trust tests pass.

Verified on main: dialog evidence landed in 7d74b41e6; trust tests Rust 25 Python 25 pass.

Review gap fixed separately: trust questions must name a workspace or folder.
