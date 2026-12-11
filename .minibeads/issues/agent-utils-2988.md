---
title: 'agentctl-live-model-change: change an idle Muse pane model without restart and update its record'
status: closed
priority: 1
issue_type: feature
labels:
- agentctl
- harness
created_at: 2026-12-11T21:17:10.000000000+00:00
updated_at: 2026-12-11T22:00:00.000000000+00:00
---

# Description

`agentctl set-model NAME MODEL` (#1396 agentctl-console-effort-model) records
a relaunch override only. A person can change a Muse pane in session with
`/model MODEL`, but agentctl metadata then stays stale. The owner asked on
2026-12-11 ET for one simple command that changes the pane without restart
and updates agentctl at once.

A disposable Muse 1.4.29 session proved the direct form on 2026-12-11 ET.
Its menu names `/model [<model-id>]`. A direct switch answers
`Model set to MODEL`, sometimes with a session-only suffix. A later real
agentctl-path smoke on a throwaway idle pane proved the bracketed paste too:
an exact model is named by the answer while the footer shows a display
label, and an alias is kept in the footer while the answer names its
canonical model. The pane was restored and stopped. A session without
model selection answers `model selection is not available for this session`.
Muse may also save a catalogued model as the user's saved default. Agentctl
must disclose that harness effect, not hide it.

The tree has no proved direct model form and success answer for Claude Code
or Codex. Their code only recognizes pickers. AgentCloud restart resumes the
same cloud session and does not patch its model, so recording an override as
success is false today.

# Design

Extend the existing verb with `agentctl set-model NAME MODEL --live`. A new
verb would split one record operation across two names. Plain `set-model`
keeps its relaunch meaning, except that AgentCloud refuses by name because
neither plain recording nor restart patches the cloud session.

Live mode is a direct typed operation, never `agentctl send` and never the
generic queue. The command text is built only inside the operation, so text
shape grants no authority. It holds the lifecycle and pane target locks,
refuses pending or in-flight queue work, and requires a verified idle Muse
pane with an empty editor and no queued user-interface input.

The guarded composer pastes `/model MODEL` once and presses Enter once.
Success needs one new trailing strict model answer, an idle empty editor,
and a request binding: the answer names the requested exact model, or the
footer keeps the requested alias. Two answers prove nothing. Only then does one record save update
`model_override`, `resolved_model`, and the effective effort. An already
matching footer types nothing. A definite refusal or uncertain outcome
updates no metadata. Uncertain input is never retried automatically.

Journal-tail model reading from #2838 agentctl-model-failure-idle is not
needed for this proof. The proved screen answer and footer are immediate,
and the existing resolved field makes status and list agree. Manual switches
and latest-model probes remain #2838 work.

Claude Code, Codex, headless, relay, foreign, unknown, and other records
refuse live mode by name with their relaunch or pane remedy. Python keeps
`set-model` as a named Rust-only command and accepts `--live` in help.

# Acceptance Criteria

- An idle Muse pane switches with one paste and one Enter. The result,
  record, status, and list name the new model at once.
- A pane already on the model types nothing and still updates the record.
- Mid-turn, staged draft, queued queue or user-interface input, paused,
  unreachable, and truncated-footer cases refuse before typing.
- A harness refusal updates no metadata. An unproved paste, Enter, picker,
  or answer is uncertain, updates no metadata, and types nothing twice.
- Claude Code and Codex refuse live mode by name and name restart. Headless
  names its relaunch path. AgentCloud refuses plain and live set-model.
- Event and fixture tests use fakes only. Help, user guide, Python surface,
  differential, and harness support matrix agree in the same commit.

# Notes

Related: #1396 agentctl-console-effort-model and #2838
agentctl-model-failure-idle. This issue does not claim #2838 done. Its idle
proof, journal-tail status, and proven raw-send work remain separate.

[spacecraft-preview] Filed from the owner's 2026-12-11 ET request.

Resolution: `set-model --live` ships for idle local Muse panes, with strict
answer and footer proof, no metadata on uncertainty, named refusals for
Claude Code, Codex, headless, relay, foreign, and AgentCloud records, and
fake event tests. Journal-tail status remains #2838
agentctl-model-failure-idle, because screen proof is immediate and the
existing resolved field makes status and list agree.
